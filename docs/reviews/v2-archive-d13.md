# D13 runtime pager and decode-memory proof

**Status: measured outcomes complete, hard-bound and decode-memory approval
remain BLOCKED.** This report is the repo-visible evidence and D14/D08R handoff
for `agenturm-acy.4.17` / PR #649. It records exact units, commands and
captured results separately from the missing owner approvals and unsupported
runtime enforcement boundaries. No production wiring, schema, migration, or
permission change is included; all tests use isolated synthetic data.

## Candidate

- Base SHA: `6eaa1505dc1d6c691293c93b2cadcbdad167e7d0` (`D08I: bounded V5 locator reads`)
- Prior D13 SHA: `a11f5474b2e38796fd5c06cc8278e4a3d05ba20e`
- Implementation head: `4d80c6a592f7747c3a9e4f25412012b76f51e909` (`Address D13 review findings on decode memory and proof controls`)
- Branch: `v2/D13`; PR: [#649](https://github.com/abhishekash/agenturm/pull/649)
- Evidence record path: `docs/reviews/v2-archive-d13.md` (this report); HTML
  companion `docs/reviews/v2-archive-d13.html`.

This evidence record is committed in the docs-only commit immediately after
the implementation head above. The code validated on `4d80c6a5` is unchanged
by this report.

## Pinned limits and exact units

Owner approval reference: `owner-approval-2026-12-22`.

| Unit | Sparse | Continuous | Meaning |
|---|---:|---:|---|
| Locator work units | 536 | 136 | Raw locator read probes, latest-revision probes, and every revalidation read |
| SQLite VM steps | 65,536 | 65,536 | Exact `SQLITE_STMTSTATUS_VM_STEP` completed-statement work |
| Measured pager page acquisitions | 4,096 | 2,048 | `SQLITE_DBSTATUS_CACHE_HIT + SQLITE_DBSTATUS_CACHE_MISS` (hits + misses), a measured result ceiling, **not** a hard runtime bound |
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
| Isolated child process peak HWM (one run) | 7,712 KiB | Child process peak RSS/HWM; varies with process baseline, no approved numeric ceiling |
| Isolated child measured heap peak | 526,848 bytes | Must be covered by the child process HWM (asserted) |

## Commands and captured results

All commands ran in `/tmp/opencode/wt-v2-d13` with
`CARGO_TARGET_DIR=/tmp/opencode/target-d13` unless noted.

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-sqlite-metrics v2_d13_ -- --nocapture` | PASS | 2 passed, 0 failed. Prepared-statement overshoot up to 2 at ceiling 1; fresh prepare observed exactly 2 pager acquisitions (1 overshoot) with 0 VM steps and 0 completed statements. |
| `cargo test --locked -p agenturm-sqlite-metrics` | PASS | 6 passed, 0 failed, 0 ignored; 0 doc-tests. |
| `cargo test --locked -p agenturm-store v2_d13_ -- --nocapture` | PASS | 10 passed, 0 failed, 1 ignored (the ignored test is the child probe spawned by `v2_d13_memory`). |
| `cargo test --locked -p agenturm-store` | PASS | 709 passed, 0 failed, 5 ignored across all binaries; 0 doc-tests. |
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
- **`v2_d13_memory`**: exact Rust heap accounting for max and metadata-heavy
  blocks (table above); scratch is the codec constant and is passed explicitly
  to the verdict; process peak is measured in an isolated child process and
  asserted to cover the measured heap peak and resident frame; all 16 malformed
  frame cases rejected pre-decode with 0 allocations/bytes/peak; oversize
  SQLite frame rejected before BLOB load. Full verdict for `Missing` approval
  is **BLOCKED**, with peak, retained, stack-scratch, and process-peak units
  recorded as separate inputs.
- **`v2_d13_decode_memory_verdict_controls`**: `Approved` passes at and below
  exact numeric limits for all four units and blocks when any one of peak,
  retained, stack scratch, or process peak exceeds its limit by one; `Missing`
  remains **BLOCKED**.
- **`v2_d13_enforcement_controls`**: exact in-engine cap passes at/below the
  maximum with zero overshoot and blocks on overshoot or observed over-limit;
  exact runtime accounting passes with nonzero statement work and blocks on
  overshoot, missing statement/VM accounting, or sampled enforcement.
- **`v2_d13_resume`**: sparse interruption budget 328 → pager 329, overshoot 1,
  partial 10 rows, resumed 1 row; continuous budget 328 → pager 331, overshoot
  3, partial 13 rows, resumed 12 rows; resume chains completed with no
  duplicates or omissions; `database_state` now fingerprints source/session
  keys, observations, locators, blocks, batches, receipts, `store_meta`,
  `retention_state`, and `sqlite_master` schema/index state and was unchanged
  across all reads.
- **`v2_d13_corrupt_and_oversize_inputs_rejected_without_leak_or_state_change`**:
  wrong-domain filtered; corrupt frame rejected without marker leak or state
  change; oversize frame rejected at 524,345 vs 524,344 limit before BLOB
  materialization; state unchanged.
- **`v2_d13_owner_cap_preserved`**: 256 owners accepted, 257 rejected with
  `authorized owner count exceeds its bound`.
- **`v2_d13_approved_sparse_continuous_ceilings`**: limit 16 sparse measured
  273 locator units (ceiling 536), 21,561 VM steps (ceiling 65,536), 1,703 pager
  acquisitions (ceiling 4,096), 0 overshoot, complete; continuous measured 85
  locator units (ceiling 136), 26,847 VM steps (ceiling 65,536), 893 pager
  acquisitions (ceiling 2,048), 0 overshoot, complete. Both hard-bound and
  runtime verdicts remain **BLOCKED** because sampled progress cannot prove a
  hard runtime cap.

## Separate outcomes

| Outcome | Status | Basis |
|---|---|---|
| Measured V5 sparse/continuous work inside `owner-approval-2026-12-22` ceilings | PASS (measured) | Nonzero measurements within 536/136 locator units, 65,536 VM steps, 4,096/2,048 measured pager acquisitions; complete coverage; 256-owner cap preserved and 257 rejected. |
| Strict runtime pager hard bound | BLOCKED | SQLite progress callbacks sample cache counters after page acquisition; one-unit (and larger) overshoot reproduced. Needs an exact in-engine acquisition cap or a conservative preflight upper bound. |
| Exact SQL statement/runtime work accounting at a budget boundary | BLOCKED | Fresh prepare/schema work acquires pages with 0 completed statements and 0 VM steps; sampled progress cannot prove no unaccounted work inside a VM opcode. |
| Decode-memory proof including scratch, metadata, native workspace, and process peak | BLOCKED | Exact Rust heap, codec stack scratch, and isolated process peak are measured and asserted, but no independently reviewed numeric decode-memory ceiling exists (`DecodeMemoryApproval::Missing`). Measured values are not an approved ceiling. |

## Open risks

1. No independently reviewed numeric decode-memory ceiling covers Rust peak and
   retained allocations, the 16,384-byte decompression stack scratch, native
   Zstd workspace, SQLite frame materialization, and process peak. The verdict
   stays **BLOCKED** until owner approval supplies numeric limits for all four
   measured units.
2. SQLite progress sampling cannot enforce a strict page-acquisition cap:
   prepared statements and fresh schema preparation overshoot. Hard-bound
   closure requires an exact enforcement boundary or preflight bound.
3. Fresh connection schema preparation acquires pager pages before any
   completed statement exists, so runtime SQL accounting is incomplete for that
   path.
4. Process peak HWM varies with binary/environment baseline; the recorded
   value (7,712 KiB in one run) is a measurement, not an approved ceiling.
5. Measured pager ceilings are result ceilings only; they must never be
   presented as hard runtime bounds.

## D14 and D08R handoff

- **D08R (`agenturm-acy.4.9`)**: Carry the separate outcomes above into archive
  qualification. The measured sparse/continuous ceilings pass for the synthetic
  D13 workloads, but the pager hard bound, exact runtime accounting for fresh
  prepare, and full decode-memory verdict remain BLOCKED. Do not treat 4,096 /
  2,048 measured pager acquisitions as hard limits. Bind any final fixture
  measurements to the final candidate SHA.
- **D14 (`agenturm-acy.4.18`)**: Compose the candidate against these pinned
  limits and exact units (536/136 locator units, 65,536 VM steps each,
  4,096/2,048 measured pager acquisitions, 256 owners). Reuse the codec stack
  scratch constant, the isolated child process-peak measurement, and the
  four-unit decode-memory verdict shape. Obtain independent numeric
  decode-memory limits and a supported runtime pager enforcement boundary
  before claiming PASS for those gates.
- **Beads links / updates**:
  - D13: `agenturm-acy.4.17` — handoff and review-fix evidence recorded.
  - D08R: `agenturm-acy.4.9` — D13 measured vs BLOCKED outcomes carried.
  - D14: `agenturm-acy.4.18` — D13 evidence and open risks linked.
- Ticket acceptance reminder: these results do not close the D13 ticket by
  themselves; closure still requires independent acceptance review, and no
  production wiring, schema, migration, permission, or live data changes are
  included.
