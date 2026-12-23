# D08 archive footprint and integrity gate

**Current result: BLOCKED.** The gate and synthetic controls are implemented,
but this worktree contains no agreed A06 V1 baseline copies or D08 compressed
V2 archive fixture copies. It therefore has no actual archive ratios. Safety,
pager hard-bound, and grant-authority evidence also lack candidate-bound
proofs. Owner-approved measured limits and test-only V5 sparse/continuous
measurements are recorded below; they do not supply the missing archive inputs
or prove a strict runtime pager cap. Missing evidence is `BLOCKED`, not zero,
and cannot produce an overall `PASS`.

The V5 reader is intentionally candidate/test-only for D08I. It is not wired
into application or default store reads. The combined unmerged V5 contract is
the only accepted V5 shape in this worktree: it contains both the additive
metadata-grant schema and the ordered locator index. The earlier G-only
intermediate (`e80c374a`) was not published or accepted, and no intermediate
V5 shape is shipped. V4 DDL and behavior remain exact; no V6 is introduced.

The public typed `MetadataGrant` grant/revoke APIs persist metadata grants, but
the internal history compactor still accepts a separately constructed
`HistoryCompactionGrant`. A public metadata grant therefore does not currently
authorize archival. D08G's grant persistence tests do not establish an
operational archive-authority path. `v2_d08_grant_authority` remains
**BLOCKED** until a separate activation task adds and tests a candidate-only
bridge through the authentic compaction path; no live compactor/reader wiring
is part of D08I.

## Candidate integration (2026-12-22)

The reviewed D08I control commits were replayed without change onto the
integrated D08G squash (#641, `aa3ea81e`) plus main `4a5d3242`: `4c0ee6bf`,
`d80ece42`, `37817bee`. The candidate branch is `v2/D08I`; the preserved
reviewed control is `94ea7c04` and the preserved runner is `e96312b6`. No
per-event index or production wiring was added. Validation on candidate
`37817bee`: `v2_d05_tiered_history` 44 passed; `agenturm-store` full suite 438
passed / 4 pre-existing ignored (plus its remaining test binaries all passed);
`agenturm-sqlite-metrics` 4 passed; Python gate tests 15 passed; `cargo fmt --all
-- --check` passed; strict Clippy for `agenturm-store` and
`agenturm-sqlite-metrics` passed; `git diff --check` passed.

Independent review required a follow-up fix (`c4db4cca`) so the combined V5
locator schema is accepted by shared admission, archive and archive-slot
verification helpers while the strict V4 and V5 validators stay strict. That
commit adds the V5 admission/archive/exact-read/integrity round trip and
archived-frame corruption test (4 `d08g_tests` passed; full `agenturm-store`
suite passed), plus a guard keeping the unbudgeted V4 reader from accepting a
V5 schema. Independent re-review approved the fix. These test results do not
change the gate status below: candidate-bound archive, pager hard-bound and
grant-authority evidence remain BLOCKED.

## D13 runtime pager and decode-memory evidence (2026-12-22)

Full D13 evidence and the explicit D08R/D14 handoff are recorded in
`docs/reviews/v2-archive-d13.md` (HTML: `docs/reviews/v2-archive-d13.html`).
Base `6eaa1505`; implementation head `4d80c6a5` (`v2/D13`, PR #649).

| Outcome | Status | Exact evidence |
|---|---|---|
| Measured V5 sparse/continuous work inside `owner-approval-2026-12-22` | PASS (measured) | Sparse 273 locator units / 21,561 VM steps / 1,703 pager acquisitions against ceilings 536 / 65,536 / 4,096; continuous 85 / 26,847 / 893 against 136 / 65,536 / 2,048; zero overshoot, complete coverage; 256 owners accepted and 257 rejected. |
| Strict runtime pager hard bound | BLOCKED | Prepared-statement and fresh-schema sampling observe up to 1–2 page overshoot beyond the ceiling; progress callbacks sample after acquisition and cannot cap a VM opcode. |
| Exact SQL statement/runtime accounting at a boundary | BLOCKED | Fresh connection schema preparation acquires 2 pager pages with 0 completed statements and 0 VM steps; no exact in-engine cap or preflight bound exists. |
| Decode-memory proof including scratch, metadata, native workspace, and process peak | PASS (isolated candidate probe only; not production safety) | Owner-approved 2026-12-23 inclusive limits: requested heap peak 1,048,576 B, retained 524,288 B, declared stack scratch 32,768 B, child process peak 65,536 KiB. Current run: 692,555 B heap peak, 137,442 B retained, 16,384 B declared scratch, 33,956 KiB process peak. Valid block is exactly 128 records / 262,144 decoded bytes; frame 18,273 B = 238 B header + 18,035 B compressed. D10 repeats identity fields across envelope, metadata, and replay, so this valid pseudorandom-identifier fixture is not near-incompressible. Exact/one-over count and declarations reject before declared-size allocation; oversized frame 525,401 B rejects against 525,400 B. See D08R section below. Production safety remains false. |

Validation on `4d80c6a5`: `agenturm-sqlite-metrics` 6 passed; focused
`agenturm-store v2_d13_` 10 passed / 1 ignored (child probe); full
`agenturm-store` 709 passed / 5 ignored; fmt, strict Clippy and `git diff
--check` passed. D08R (`agenturm-acy.4.9`) and D14 (`agenturm-acy.4.18`) must
carry the measured PASS and the three BLOCKED outcomes separately; measured
pager ceilings are not hard bounds.

## D08R decode-memory qualification (2026-12-23)

The D08R isolated candidate decoder probe uses only admitted `Tool` observations and the matching `PiMcpDetail` grant. A prior seed used `PermissionDecision` rows with that tool grant: admission succeeded, but D14 compaction selected zero rows because the grant's admitted observation kind is `tool`, not `permission_decision`. Tool results are restricted to `started`, `succeeded`, `failed`, or `denied`; putting large entropy in `result` is rejected. The corrected synthetic records vary only valid worker/turn/operation identifiers and event IDs. Their pseudorandom field bytes are repeated by D10's envelope/metadata/replay representation, so the exact-maximum decoded block is strongly compressible; no near-incompressible frame or impossible advertised compressed-size bound is claimed.

| Measurement | Result |
|---|---:|
| Blocks / records / uncompressed decoded bytes | 1 / 128 / 262,144 B (exact block cap) |
| Metadata header / compressed payload / full valid frame | 238 B / 18,035 B / 18,273 B |
| D10 maximum header / compressed payload / frame declarations | 1,112 B / 524,288 B / 525,400 B |
| Single decoder requested heap peak / retained | 692,555 B / 137,442 B |
| Declared stack scratch / process high-water peak | 16,384 B / 33,956 KiB |
| 16 sequential reads peak / retained / allocator calls | 692,503 B / 137,390 B / 9,049 |
| 4 concurrent readers; aggregate decoded records / bytes | 512 / 1,048,576 B |
| Concurrent per-decoder peak / retained / allocator calls | 692,539 B / 137,426 B / 9,050 |

Negative controls: stored `record_count=129`, `uncompressed_len=262145`, `compressed_len=524289`, and `header_len=1113` each reject as stored-header bounds; a `525401`-byte frame rejects against the `525400` limit. In-frame corruption controls reject bad magic, 129 records, 262145 uncompressed declaration, and 524289 compressed declaration. The count mutation uses metadata version at bytes `12..14` and record count at bytes `14..16`; the valid metadata version remains intact. These are pre-decompression declaration checks, not evidence that a legal compressed frame reaches the declaration limits. This is a test-only probe with `production_safety=false`; the prior blocked production/overall safety gates remain blocked.

## Method

Run `scripts/storage_v2_archive_gate.py` with an explicit JSON evidence bundle
and an artifact root containing disposable copies of both arms:

```sh
python3 scripts/storage_v2_archive_gate.py \
  --evidence /path/to/d08-evidence.json \
  --artifact-root /path/to/d08-artifacts
```

The evidence schema is `agenturm-storage-v2-archive-evidence/3`. The required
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
- **`v2_d08_read_bounds`** — requires candidate-bound sparse and continuous
  measurements for locator work, exact completed-statement VM steps from
  `SQLITE_STMTSTATUS_VM_STEP`, approximate progress-callback counts, pager
  acquisitions, cache misses, complete coverage, approved ceilings, and
  `owner-approval-2026-12-22`. Locator work is the sum of raw locator read
  probes (including the terminal no-row stream read), latest-revision probes,
  and every locator revalidation read. Pager acquisitions are
  `SQLITE_DBSTATUS_CACHE_HIT + SQLITE_DBSTATUS_CACHE_MISS` across the connection
  and attached pagers. It also requires a passing candidate-bound test of the
  256-authorized-owner limit and 257-owner rejection. Cache misses are not
  physical I/O. Progress callbacks
  are only an approximate interruption/sampling mechanism and are not VM steps.
  Decoded-byte observations remain diagnostic; no decoded-byte ceiling is
  approved or gated.
- **`v2_d08_pager_hard_bound`** — requires candidate-bound proof of a strict
  runtime pager-acquisition cap. SQLite only permits cache-counter sampling in
  progress callbacks, so the current implementation can overshoot between
  callbacks/within a VM opcode. It checks post-read deltas, reports measured
  overshoot, marks exceeded reads incomplete, and fails measured-ceiling
  overruns, but it does not prove a hard runtime ceiling. This check is
  **BLOCKED** until a sound hard-bound mechanism and test exist.
- **`v2_d08_grant_authority`** — requires candidate-bound evidence that a
  persisted public metadata grant authorizes the authentic compaction path.
  That bridge is not implemented and is **BLOCKED** as described above.

The summary prints the per-fixture allocated-byte ratio and all six check
statuses. Overall status is `FAIL` if any check fails, otherwise `BLOCKED` if
any check is blocked, and only `PASS` if all six pass. The process exits 0,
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
| `v2_d08_read_bounds` | BLOCKED | Test-only measurements and owner-approved measured limits exist, but no final candidate-bound evidence bundle is present. |
| `v2_d08_pager_hard_bound` | BLOCKED | Pager acquisitions are sampled by SQLite progress callbacks; strict runtime overshoot cannot be bounded by this mechanism. |
| `v2_d08_grant_authority` | BLOCKED | Public typed metadata grants are not consumed by the internal compaction path; activation and candidate-bound proof are a separate task. |

### Test-only V5 bounded-read measurements

`cargo test -p agenturm-store --test v2_d05_tiered_history v2_d08_bounded_read
-- --nocapture` runs the sparse and continuous cases against an independent
file-backed synthetic archive. Each case opens a fresh connection after the
archive is built. The sparse query returns four matching records while scanning
256 locators; the continuous query returns the first 16 records plus one
look-ahead record. The counters are connection-wide SQLite pager-cache
acquisitions, not operating-system or device I/O.

| Workload | Locator read probes | Latest-revision probes | Revalidation probes | Total locator work units | Exact VM steps | Completed SQL statements | Approx. progress callbacks | Pager page acquisitions (hits + misses) | Cache misses | Decoded bytes (diagnostic) | Approved locator ceiling | Approved VM ceiling | Approved measured pager ceiling |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Sparse | 261 | 4 | 8 | 273 | 21,561 | 324 | 29,279 | 1,696 | 32 | 41,472 | 536 | 65,536 | 4,096 |
| Continuous | 34 | 17 | 34 | 85 | 26,847 | 276 | 27,995 | 877 | 19 | 20,736 | 136 | 65,536 | 2,048 |

The measurements now charge every ordered-stream locator read before query
execution, every raw locator row used by latest-revision probes, candidate
revalidation, and the second locator read in archived-scope revalidation. The
owner approved the three per-workload limits on 2026-12-22; evidence must use
the exact reference `owner-approval-2026-12-22` and still bind measurements to
the final candidate SHA. The approved pager limits are measured result
ceilings, not hard runtime ceilings. A small-budget test with a limit of 1
recorded 2 post-read acquisitions (observed overshoot: 1) and incomplete
coverage. The D08 fixture measurements above observed no overrun, but neither
result proves maximum possible overshoot. The reported
decoded-byte values are diagnostic only; decoded-byte limits remain separately
pending owner approval. These synthetic measurements do not establish
production-device I/O or process peak memory.

### Authorized-owner bound

V5 rejects more than 256 authorized owners before stream construction or SQL
work. Each owner is independently bounded to a 96-byte source ID, 512-byte
session ID, and 128-byte access domain. The V5 merge can therefore hold at most
256 deduplicated owner keys, streams, and stream heads; it performs no
owner-fan-out allocation proportional to database size. Candidate reads are
bounded by the query's configured `max_candidate_keys`. This is a fixed
cardinality/text-size memory bound, not an RSS claim; SQLite allocations and
allocator capacity are outside it. The D05 tiered target tests successful use
at exactly 256 owners and rejection at 257 before materializing streams.

### Grant authority boundary

D08G currently proves typed grant persistence, idempotent grant/revoke, and V4
compatibility. It does not prove that `MetadataGrant` authorizes compaction:
the authentic internal compaction API still requires an independent
`HistoryCompactionGrant`. No raw grant-table insertion is accepted as evidence.
The gate therefore requires `grant_authority.candidate_sha`,
`test=v2_d08g_metadata_compaction_authority`, and a passing outcome from a
future candidate-only bridge test before `v2_d08_grant_authority` can pass.

Synthetic test layouts exercise the inventory and gate controls only; they are
not A06 or D08 fixture measurements and are not represented as archive savings.
In particular, the tests demonstrate a passing synthetic 0.25 size control and
a deliberately failing 0.50 control, plus failing locator/replay omission
controls. Those test values do not qualify a real store.

## Validation

```sh
python3 -m unittest discover -s scripts -p "test_v2_d08_*.py" -v
python3 -m unittest discover -s scripts -p "test_benchmark_macos_cockpit.py" -v
cargo test -p agenturm-store --test v2_d05_tiered_history
cargo test -p agenturm-store --lib d08g_tests
git diff --check
```

The Rust integrity checks and bounded-read instrumentation must be run against
the exact candidate and supplied as evidence before their checks can pass. The
strict pager hard-bound and public-grant compaction-authority checks remain
BLOCKED until their separate implementation/proof requirements are satisfied.
No operator data, provider histories, or production homes are needed or
accepted by this gate.
