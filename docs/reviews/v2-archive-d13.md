# D13 runtime pager and decode-memory proof

**Status: measured ceilings preserved; provable hard runtime pager bound and
prewarmed exact runtime SQL accounting proven in an isolated test harness;
decode-memory approval remains BLOCKED; sampled progress and unpreamed schema
accounting remain fail-closed BLOCKED.** This report is the repo-visible
evidence and D14/D08R handoff for `agenturm-acy.4.17` / PR #649 and the
`agenturm-acy.4.20` (D08R-blocker) proof update. It records exact units,
commands and captured results separately from missing owner approvals and
unsupported runtime enforcement boundaries. No production wiring, schema,
migration, or permission change is included; all tests use isolated synthetic
data.

## Candidate

Current proof update (`agenturm-acy.4.20`):

- Base SHA: `2a9af1cabb5fd524985c44841bca1ebf5b55a439` (`[D12U] Generate four full usage fixtures for archive qualification (#651)`)
- Implementation head: `1d3b0c29366b61dd99e4a442c7e42ff37f35642e` (`[D13] Add exact in-engine pager bound and runtime SQL accounting proof`)
- Branch: `v2/d13proof`; worktree: `/tmp/opencode/wt-v2-d13proof`
- Evidence record path: `docs/reviews/v2-archive-d13.md` (this report); HTML
  companion `docs/reviews/v2-archive-d13.html`.

Prior D13 baseline (`agenturm-acy.4.17` / PR #649): candidate base
`6eaa1505dc1d6c691293c93b2cadcbdad167e7d0`, prior D13 SHA
`a11f5474b2e38796fd5c06cc8278e4a3d05ba20e`, implementation head
`4d80c6a592f7747c3a9e4f25412012b76f51e909`, branch `v2/D13`. The original D13
blocked outcomes and negative controls are still reproduced by the current
tests.

This evidence record is committed in the docs-only commit immediately after
the implementation head above. The code validated on `1d3b0c29` is unchanged
by this report.

## 4.20 proof update

The original D13 outcomes remain unchanged where enforcement is sampled or
schema state is fresh. The 4.20 proof adds an exact in-engine pager boundary
and exact engine-level runtime SQL accounting in a test-only, isolated child
process; it does not add production wiring.

### Exact pager bound and accounting mechanism

- `tests/v2_d13_hard_bound_support/mod.rs` installs a test-only SQLite
  `sqlite3_pcache_methods2` wrapper through
  `sqlite3_config(SQLITE_CONFIG_PCACHE2)` before SQLite initializes in an
  isolated child process (`AGENTURM_V2_D13_HARD_BOUND_CHILD=1`,
  `--test-threads=1`). The wrapper forwards the default PCache methods and
  refuses every `xFetch` beyond the configured cap by returning null, so SQLite
  fails closed with `OutOfMemory` instead of acquiring another page. It records
  fetch attempts, grants, denials, attached page/lookup grants, detached
  transient-cache grants, and cache create/destroy lifecycles. This is a
  qualification proof boundary only; production does not install it.
- `tests/v2_d13_hard_bound.rs` runs a 40-row synthetic fixture with a prewarmed
  schema and a read that completes with `Coverage::Complete`. Exact runtime SQL
  accounting requires: schema prewarmed (`schema_prewarmed=true`), attempts
  classified as grants plus denials, every grant attributed to an attached
  page, attached lookup, or detached transient cache, attached page grants
  matching pager acquisitions, cache create/destroy conservation when detached
  grants occur, nonzero progress callbacks plus completed statements and VM
  steps whenever SQL pager work occurs, zero overshoot, and exact-cap
  enforcement. Any missing condition returns `Blocked`.
- Fresh connections without schema prewarm are explicitly fail-closed
  (`schema_prewarmed=false`): SQLite's internal schema-initialization SQL
  executes before trace/profile coverage and is not claimed as accounted work.

### Captured hard-bound evidence

- **Baseline (no cap, prewarmed schema, complete read)**: attached pager
  acquisitions 335 (equal to attached page grants), attached lookup grants
  0, detached transient-cache grants 224 across 56 created/destroyed caches,
  an engine total of 559 page grants; 126 completed statements, 11,241 VM
  steps, 12,841 progress callbacks, overshoot 0. Exact runtime accounting
  verdict **PASS**; exact hard-bound verdict **PASS**. The 224 detached grants
  are real engine page-cache fetches not counted by
  `SQLITE_DBSTATUS_CACHE_HIT/MISS` on attached pagers; the wrapper accounts for
  them explicitly.
- **Exact cap 559 (baseline engine grants)**: query completes, granted 559,
  denied 0, same statements/VM/pager; hard-bound verdict **PASS**.
- **Exact cap 558 (one below baseline)**: query fails closed
  (`OutOfMemory`), granted 558, denied 1, pager acquisitions 334 equal to
  attached page grants, no grant above the cap; hard-bound verdict **PASS**
  because grants stayed within the cap while the read did not complete.
- **Exact cap 1**: query fails closed, granted 1, denied 1, pager acquisitions
  1; hard-bound verdict **PASS** (grants within cap, no completion).
- **Fresh unpreamed schema negative control (no cap)**: pager acquisitions 340,
  engine grants 564 (5 more than baseline), statements 126 and VM steps 11,241
  unchanged; exact runtime accounting verdict **BLOCKED**
  (`schema_not_prewarmed`). This reproduces the original D13 fresh-prepare
  accounting gap.
- **Sampled progress negative control (pager budget 1, no cap)**: pager
  acquisitions 2, engine grants 2, overshoot 1, `Coverage::Incomplete`;
  sampled hard-bound and runtime accounting verdicts **BLOCKED**. Sampled
  SQLite progress is not a hard bound and is not accepted by the proof.

`v2_d13_enforcement_controls` adds exact runtime accounting cases: the valid
attributed case passes and 11 negative cases remain blocked:
`schema_not_prewarmed`, `fetch_denied`, `attempts_unclassified`,
`grants_unattributed`, `pager_mismatch`, `cache_lifecycle`,
`missing_statements`, `missing_vm_steps`, `missing_callbacks`, `overshoot`,
and `sampled_enforcement`.

### Decode-memory approval status

`DECODE_MEMORY_APPROVAL` is explicitly `DecodeMemoryApproval::Missing`. The
numeric approval owner decision still required is:

`owner approval of numeric limits for four decoder units: max_peak_requested_bytes, max_retained_requested_bytes, max_stack_scratch_bytes, max_process_peak_kib`

`owner-approval-2026-12-22` pins locator, VM, measured pager, and owner units
only; it does not approve decode-memory ceilings. Measured values in this run
(max-block retained 264,704 bytes, peak 526,848 bytes, 130 allocations; tiny
blocks 3,200/3,840 bytes; oversize SQLite frame rejected at 19,133 allocated /
8,318 peak delta; isolated child HWM 7,108 KiB) remain measurements, not an
approved ceiling. The decode-memory verdict stays **BLOCKED** until the owner
supplies explicit numeric limits for all four units; no approval is
fabricated.

## Pinned limits and exact units

Owner approval reference: `owner-approval-2026-12-22`.

| Unit | Sparse | Continuous | Meaning |
|---|---:|---:|---|
| Locator work units | 536 | 136 | Raw locator read probes, latest-revision probes, and every revalidation read |
| SQLite VM steps | 65,536 | 65,536 | Exact `SQLITE_STMTSTATUS_VM_STEP` completed-statement work |
| Measured pager page acquisitions | 4,096 | 2,048 | `SQLITE_DBSTATUS_CACHE_HIT + SQLITE_DBSTATUS_CACHE_MISS` (hits + misses), a measured result ceiling, **not** a hard runtime bound; the isolated exact PCache cap is the separate proof mechanism |
| Authorized owners | 256 | 256 | Rejected at 257 before stream construction or SQL work |

Decode-memory units recorded by `v2_d13_memory` (bytes unless noted):

| Unit | Observed / derived value | Notes |
|---|---:|---|
| Max frame bytes | 524,344 | `HEADER_BYTES + MAX_BLOCK_COMPRESSED_BYTES` (56 + 524,288) |
| Max uncompressed bytes | 262,144 | 128 records maximum with 4-byte length framing |
| Max records | 128 | Codec structural limit |
| Record framing bytes | 512 | 128 × 4-byte lengths |
| Record Vec metadata | 3,072 | 128 × `size_of::<Vec<u8>>()` (24) |
| Decoded block struct | 88 | `size_of::<DecodedBlock>()` |
| Decompress stack scratch | 16,384 | Exposed from codec as `DECOMPRESS_STACK_SCRATCH_BYTES` and used by the decoder's actual stack chunk |
| Max-block frame / compressed length | 262,218 / 262,162 | Synthetic worst-case valid block |
| Max-block retained requested bytes | 264,704 | Record copies (261,632) + Vec metadata (3,072) |
| Max-block peak requested bytes | 526,848 | Payload (262,144) + retained records metadata (264,704) |
| Max-block bytes allocated / alloc calls | 526,848 / 130 | Global-allocator exact accounting |
| Tiny-record retained / peak requested bytes | 3,200 / 3,840 | 128 one-byte records; metadata-dominated case |
| Oversized SQLite frame failure | 524,345-byte frame, 19,133 bytes allocated, peak delta 8,318 | `length(frame)` precheck rejected before BLOB materialization (far below frame length) |
| Isolated child process peak HWM (this run) | 7,108 KiB | Child process peak RSS/HWM; varies with process baseline, no approved numeric ceiling (a prior run recorded 7,712 KiB) |
| Isolated child measured heap peak | 526,848 bytes | Must be covered by the child process HWM (asserted) |

## Commands and captured results

All commands ran in `/tmp/opencode/wt-v2-d13proof` with the worktree default
Cargo target directory.

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-sqlite-metrics v2_d13_ -- --nocapture` | PASS | 2 passed, 0 failed, 0 ignored (4 filtered). Prepared-statement overshoot reproduced for maxima 1..32 (additional 1–2 pages); fresh prepare observed 2 pager acquisitions, 1 overshoot, 1 callback, 0 VM steps, 0 completed statements. |
| `cargo test --locked -p agenturm-sqlite-metrics` | PASS | 6 passed, 0 failed, 0 ignored; 0 doc-tests. |
| `cargo test --locked -p agenturm-store --test v2_d13_acceptance -- --nocapture` | PASS | 34 passed, 0 failed, 0 ignored (8 D13 integration tests plus 26 included source-module tests). |
| `cargo test --locked -p agenturm-store --test v2_d13_memory -- --nocapture` | PASS | 28 passed, 0 failed, 1 ignored (isolated child probe spawned by the parent test). |
| `cargo test --locked -p agenturm-store v2_d13_ -- --nocapture` | PASS | 11 passed, 0 failed, 2 ignored across D13 test binaries: acceptance 8 passed/0 ignored, hard_bound 1 passed/1 ignored, memory 2 passed/1 ignored; both ignored tests are isolated child probes spawned by their parent tests. |
| `cargo test --locked -p agenturm-store` | PASS | 811 passed, 0 failed, 8 ignored across all store test binaries and doc-tests; 6 pre-existing lib ignored tests plus the 2 D13 isolated child probes. |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy -p agenturm-sqlite-metrics -p agenturm-store --all-targets --locked -- -D warnings` | PASS | Strict Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |

### Captured D13 test outcomes

- **`v2_d13_overshoot`**: limit 1 observed 2 pager acquisitions (0 hits, 2
  misses), overshoot 1, 1 callback, 0 completed statements, 0 VM steps, 0
  locator units, 0 rows, incomplete coverage. `hard_pager_bound_verdict` with
  sampled SQLite progress returned **BLOCKED**; the one-unit counterexample
  never yields a hard-bound PASS.
- **`v2_d13_runtime`**: fresh prepare observed 2 pager acquisitions, 1 callback,
  0 VM steps, 0 completed statements, prepare interrupted. Boundary runs:
  budget 1 → pager 2 / overshoot 1 / statements 1 / VM 9;
  budget 2 → pager 2 / overshoot 0 / statements 1 / VM 9;
  budget 4 → pager 6 / overshoot 2 / statements 2 / VM 42;
  budget 8 → pager 8 / overshoot 0 / statements 3 / VM 56;
  budget 16 → pager 20 / overshoot 4 / statements 7 / VM 631.
  6 definitions, 2 sampled closures, all verdicts **BLOCKED**. Open risk:
  fresh prepare/schema SQL work has zero completed-statement VM accounting.
- **`v2_d13_hard_bound_exact_runtime_accounting`**: isolated child proof
  evidence: baseline pager 335 / engine grants 559 (335 attached page grants,
  0 attached lookup, 224 detached grants across 56 caches), statements 126,
  VM 11,241, callbacks 12,841, exact runtime verdict **PASS**, exact hard-bound
  verdict **PASS**; cap 559 completes with 0 denials; cap 558 fails closed with
  558 grants / 1 denial / 334 pager; cap 1 fails closed with 1 grant / 1
  denial / 1 pager; fresh unpreamed schema has 340 pager / 564 engine grants
  and exact verdict **BLOCKED**; sampled budget 1 has 2 pager / 2 engine
  grants / overshoot 1 and sampled hard/runtime verdicts **BLOCKED**.
- **`v2_d13_memory`**: exact Rust heap accounting for max and metadata-heavy
  blocks (table above); scratch is the codec constant and is passed explicitly
  to the verdict; process peak is measured in an isolated child process and
  asserted to cover the measured heap peak and resident frame; all 16 malformed
  frame cases rejected pre-decode with 0 allocations/bytes/peak; oversize
  SQLite frame rejected before BLOB load. Verdict with
  `DecodeMemoryApproval::Missing` is **BLOCKED**, with peak, retained,
  stack-scratch, and process-peak units recorded as separate inputs and the
  explicit owner decision printed.
- **`v2_d13_decode_memory_verdict_controls`**: `Approved` passes at and below
  exact numeric limits for all four units and blocks when any one of peak,
  retained, stack scratch, or process peak exceeds its limit by one; `Missing`
  remains **BLOCKED** and the approval status is explicit.
- **`v2_d13_enforcement_controls`**: exact in-engine cap passes at/below the
  maximum with zero overshoot and blocks on overshoot or observed over-limit;
  exact runtime accounting passes with nonzero statement work and blocks on
  overshoot, missing statement/VM accounting, callbacks, attribution,
  lifecycle, denial, schema prewarm, or sampled enforcement (11 blocked
  control cases).
- **`v2_d13_resume`**: sparse interruption budget 328 → pager 329, overshoot 1,
  13,992 callbacks, 145 statements, 12,988 VM steps, partial 10 rows, resumed
  1 row; continuous budget 328 → pager 331,
  overshoot 3, 14,756 callbacks, 146 statements, 13,962 VM steps, partial 13
  rows, resumed 12 rows; resume chains completed with no duplicates or
  omissions; `database_state` fingerprints source/session keys, observations,
  locators, blocks, batches, receipts, `store_meta`, `retention_state`, and
  `sqlite_master` schema/index state and was unchanged across all reads.
- **`v2_d13_corrupt_and_oversize_inputs_rejected_without_leak_or_state_change`**:
  wrong-domain filtered; corrupt frame rejected without marker leak or state
  change; oversize frame rejected at 524,345 vs 524,344 limit before BLOB
  materialization; state unchanged.
- **`v2_d13_owner_cap_preserved`**: 256 owners accepted, 257 rejected with
  `authorized owner count exceeds its bound`.
- **`v2_d13_approved_sparse_continuous_ceilings`**: limit 16 sparse measured
  66 locator units (ceiling 536), 13,908 VM steps (ceiling 65,536), 352 pager
  acquisitions (ceiling 4,096), 0 overshoot, complete; continuous measured 114
  locator units (ceiling 136), 28,050 VM steps (ceiling 65,536), 656 pager
  acquisitions (ceiling 2,048), 0 overshoot, complete. Both sampled hard-bound
  and runtime verdicts remain **BLOCKED** in this test because sampled progress
  cannot prove a hard runtime cap; the separate isolated exact-cap proof is
  reported above.

## Separate outcomes

| Outcome | Status | Basis |
|---|---|---|
| Measured V5 sparse/continuous work inside `owner-approval-2026-12-22` ceilings | PASS (measured) | Nonzero measurements within 536/136 locator units, 65,536 VM steps, 4,096/2,048 measured pager acquisitions; complete coverage; 256-owner cap preserved and 257 rejected. |
| Strict runtime pager hard bound | PASS (independent test-only proof) | Test-only exact PCache `xFetch` cap: baseline 559 engine grants; cap 559 completes with 0 denials; cap 558 and cap 1 fail closed with grants never above cap. Sampled progress remains **BLOCKED** and is a negative control. Caveat: no production wiring or installed product boundary yet. |
| Exact SQL statement/runtime work accounting at a runtime boundary | PASS for prewarmed-schema windows (fail-closed elsewhere) | Prewarmed baseline attributes all 559 engine grants (335 attached page + 0 attached lookup + 224 detached transient), matches pager acquisitions 335, requires nonzero statements 126 / VM 11,241 / callbacks 12,841, zero overshoot. Fresh unpreamed schema (340 pager / 564 grants, same 126 statements / 11,241 VM) is **BLOCKED** because internal schema SQL precedes trace/profile coverage; sampled and denied windows are **BLOCKED**. |
| Decode-memory proof including scratch, metadata, native workspace, and process peak | BLOCKED | Exact Rust heap, codec stack scratch, and isolated process peak are measured and asserted, but no independently reviewed numeric decode-memory ceiling exists (`DecodeMemoryApproval::Missing`). Measured values are not an approved ceiling. Required owner decision: numeric limits for `max_peak_requested_bytes`, `max_retained_requested_bytes`, `max_stack_scratch_bytes`, and `max_process_peak_kib`. |

## Open risks

1. No independently reviewed numeric decode-memory ceiling covers Rust peak and
   retained allocations, the 16,384-byte decompression stack scratch, native
   Zstd workspace, SQLite frame materialization, and process peak. The verdict
   stays **BLOCKED** until owner approval supplies numeric limits for all four
   measured units; `owner-approval-2026-12-22` does not cover them.
2. SQLite progress sampling cannot enforce a strict page-acquisition cap:
   prepared statements and fresh schema preparation overshoot. The exact bound
   is proven only by the test-only PCache wrapper in an isolated single-thread
   child; it is not production wiring and would need a separate approved design
   to enforce in product code.
3. Fresh connection schema preparation acquires pager pages before any
   completed statement exists, so runtime SQL accounting is incomplete for that
   path and explicitly fail-closed. The exact accounting PASS applies only to
   prewarmed-schema windows; 224 detached transient-cache grants also show that
   attached-pager `SQLITE_DBSTATUS_CACHE_HIT/MISS` alone undercounts engine
   fetches.
4. The PCache wrapper is process-global and epoch-reset; it requires isolated
   single-thread execution and must not be treated as a concurrent production
   enforcement primitive.
5. Process peak HWM varies with binary/environment baseline; the recorded
   value (7,108 KiB in this run; 7,712 KiB in an earlier run) is a measurement,
   not an approved ceiling.
6. Measured pager ceilings are result ceilings only; they must never be
   presented as hard runtime bounds. The exact proof cap is a test mechanism,
   not an approved product runtime threshold.

## D14 and D08R handoff

- **D08R (`agenturm-acy.4.9`)**: Carry the separate outcomes above into archive
  qualification. The measured sparse/continuous ceilings pass for the synthetic
  D13 workloads. Strict pager hard-bound closure is proven only with the
  test-only exact in-engine PCache cap in an isolated child; exact runtime SQL
  accounting closes only for prewarmed-schema windows and remains **BLOCKED**
  for fresh schema initialization and sampled/denied boundaries. Decode-memory
  approval remains **BLOCKED**. Do not treat 4,096 / 2,048 measured pager
  acquisitions as hard limits. Bind any final fixture measurements to the final
  candidate SHA.
- **D14 (`agenturm-acy.4.18`)**: Compose the candidate against these pinned
  limits and exact units (536/136 locator units, 65,536 VM steps each,
  4,096/2,048 measured pager acquisitions, 256 owners). Reuse the codec stack
  scratch constant, the isolated child process-peak measurement, the four-unit
  decode-memory verdict shape, and the isolated exact PCache proof harness.
  Obtain independent numeric decode-memory limits and a separately approved
  production pager enforcement boundary before claiming PASS for those gates.
- **Beads links / updates**:
  - D13 baseline: `agenturm-acy.4.17` — handoff and review-fix evidence recorded.
  - D08R blocker: `agenturm-acy.4.20` — exact pager bound, exact runtime SQL
    accounting proof, negative controls, and decode-memory approval status
    recorded.
  - D08R: `agenturm-acy.4.9` — D13 measured vs proof vs BLOCKED outcomes carried.
  - D14: `agenturm-acy.4.18` — D13 evidence and open risks linked.
- Ticket acceptance reminder: these results do not close the D13 baseline
  ticket by themselves; closure still requires independent acceptance review,
  and no production wiring, schema, migration, permission, or live data changes
  are included.
