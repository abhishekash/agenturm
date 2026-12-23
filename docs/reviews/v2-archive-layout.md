# D14 archive layout decision: D10/D11 research candidate

**Status: seven unpruned workloads attempted; six pass the 30% physical
reclamation size gate, payload-heavy fails honestly, and format promotion is
DO_NOT_PROMOTE.** Strict pager runtime bounds, decode-memory proof, and the
separately blocked D08 safety proof suite remain **BLOCKED**. The frozen V5
`CompactStore` comparison arm is preserved, but V5 is not the archive candidate.
This work is test-only/prototype; it adds no production schema, migration,
format allocation, public API, or permission change and does not promote V5.
All runs used isolated synthetic homes only.

## Candidate and scope

- Ticket: `agenturm-acy.4.18` (D14).
- Base SHA: `2a9af1cabb5fd524985c44841bca1ebf5b55a439`.
- Branch: `v2/D14` in `/tmp/opencode/wt-v2-d14`.
- Evidence implementation head: `16c173c4ad6d49dd3aa878528d67018874d873cb`
  (`fix(storage): clean D14 research candidate clippy and D04 fixture compatibility`).
- Candidate format: D10 compressed block frames with `InlineReplay` exact replay
  protection composed with the D11 sparse owner-time directory, hot rows,
  metadata/content grant adapters, transactional admission, D06 exact replay,
  D07 integrity checks, and supported bounded restartable reclamation.
- Candidate schema version: test-only `1401` in `v2_d14_candidate.rs`; no
  production migration or format version was added.
- Largest frame/codec block: 128 records and 262,144 uncompressed bytes.
- Comparison arm: the V5-composed runner/evidence path remains in
  `composition.rs` as `v2_d14_v5_comparison_runner`; it is not the candidate
  measured by this gate.
- Evidence artifacts: `/tmp/opencode/d14-out-16c173c4/d14-evidence.json`,
  `d14-attestation.json`, `checksums.json`, and the sealed/reclaimed `work/`
  layouts. The evidence binds seed `35035`, candidate SHA `16c173c4...`, and
  every workload to one SHA.

## Transactional lifecycle exercised

Every workload uses real admission and reader APIs, not fixture tables assembled
offline:

1. A fresh V1 baseline store and a fresh D14 candidate store admit every A01
   fixture batch through real `commit_batch`/`admit_batch` transactions.
2. Content or metadata grants are persisted (D10/D11-compatible grant rows) for
   the fixture sources, sessions, and observation kinds, plus a separate
   replay-probe grant.
3. Candidate compaction encodes and writes `InlineReplay` blocks, records the
   owner-time directory, deletes only blocks already represented in the
   directory, and uses a WAL-truncating checkpoint hygiene during/after
   compaction.
4. D06 exact replay resolves an archived probe block; the probe batch and the
   fixture's last batch replay through admission. Revoking the replay grant
   takes effect (`GrantChanged`/denied exact replay), while remaining grants
   still work.
5. D07 integrity checks decode the candidate blocks, verify directory/block
   agreement, hot-row digests, payload digests, schema/version, and an empty
   compaction journal. A corrupt-block probe is rejected and removed.
6. Baseline and sealed candidate stores are quiesced and copied by a sealed
   family copy. Layouts and attribution are measured from the sealed files.
7. Supported bounded restartable reclamation runs on a copy of the sealed
   archive using an owner-only `0700` staging directory with a `0600` marker,
   free-space preflight, verified candidate projection, fault-injected and
   process-kill restart boundaries, cutover, post-verification, and active
   reader exclusion. Offline `VACUUM INTO` is **not** used as a supported
   lifecycle substitute.

The 30% gate is evaluated only on the physically reclaimed after layout:
`archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30`. No averages,
no workload pruning, no threshold changes, and free SQLite pages are never
counted as savings. The sealed-before layout is recorded diagnostically; its
allocated bytes are deliberately larger than the reclaimed layout.

## Gate measurements

All byte counts are filesystem allocated bytes unless marked raw. Baseline raw
and allocated differ only where filesystem block allocation rounds the file.
Final reclaimed layouts contain exactly three counted entries: the main
`history.sqlite`, its `032768`-byte `-shm` sidecar, and a zero-byte owner lock
file. WAL and journal are zero in final layouts; the candidate uses WAL during
the lifecycle. The allocation attribution reports main/locator/replay/blob
components within the sealed/reclaimed main database.

| Workload | Status | Elapsed ms | Baseline alloc (raw) | Sealed archive alloc (raw) | Reclaimed alloc (raw) | Reclaimed / baseline | Peak disk bytes | Conservative writes | Reclaimed bytes | Free-space preflight |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tool-heavy | PASS | 5,382 | 12,857,344 (12,857,344) | 13,029,376 (13,029,376) | 2,707,456 (2,707,456) | 21.06% | 28,781,912 | 23,743,832 | 10,354,688 | 40,749,568 |
| tiny | PASS | 437 | 983,040 (983,040) | 806,912 (806,912) | 249,856 (249,856) | 25.42% | 1,864,984 | 1,676,568 | 589,824 | 3,502,080 |
| standard | PASS | 4,925 | 15,273,984 (15,273,984) | 14,475,264 (14,475,264) | 2,678,784 (2,678,784) | 17.54% | 31,644,848 | 25,074,864 | 11,829,248 | 45,267,968 |
| large | PASS | 392,168 | 765,059,072 (765,050,880) | 715,120,640 (715,112,448) | 120,348,672 (120,344,576) | 15.73% | 1,551,274,456 | 1,197,064,664 | 594,796,544 | 2,234,759,168 |
| telemetry-heavy | PASS | 63,239 | 189,624,320 (189,624,320) | 335,933,440 (335,933,440) | 19,398,656 (19,394,560) | 10.23% | 691,374,920 | 413,494,088 | 316,567,552 | 1,049,824,768 |
| payload-heavy | FAIL | 11,694 | 27,291,648 (27,291,648) | 27,238,400 (27,238,400) | 20,541,440 (20,537,344) | 75.27% | 75,134,320 | 109,376,880 | 6,729,728 | 85,152,768 |
| long-id | PASS | 13,949 | 82,382,848 (82,382,848) | 111,509,504 (111,509,504) | 3,391,488 (3,391,488) | 4.12% | 226,430,208 | 124,964,096 | 108,150,784 | 348,499,968 |

Workload observations: tool-heavy 20,000 (A01 projection digest
`dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37`); tiny
1,000; standard 20,000; large 1,000,000; telemetry-heavy 150,000;
payload-heavy 8,000 (4,000 payloads, 16,382,400 payload text bytes / 16,480,000
stored payload bytes); long-id 20,000.

Compaction and replay inventory for the completed candidate runs:

| Workload | Blocks written | Records archived | Archived block bytes | Directory rows | Final hot rows | Batches | Last-batch replay | Exact archived replay | Grant revocation denied |
|---|---:|---:|---:|---:|---:|---:|---|---|---|
| tool-heavy | 201 | 20,001 | 2,326,608 | 201 | 0 | 81 | replay | yes | yes |
| tiny | 11 | 1,001 | 106,870 | 11 | 0 | 3 | replay | yes | yes |
| standard | 201 | 20,001 | 2,146,804 | 201 | 0 | 11 | replay | yes | yes |
| large | 8,001 | 1,000,001 | 109,475,852 | 8,001 | 0 | 491 | replay | yes | yes |
| telemetry-heavy | 1,193 | 150,001 | 16,665,486 | 1,193 | 0 | 149 | replay | yes | yes |
| payload-heavy | 401 | 8,001 | 1,124,475 | 401 | 0 | 251 | replay | yes | yes |
| long-id | 201 | 20,001 | 2,330,266 | 201 | 0 | 11 | replay | yes | yes |

The extra archived record per workload is the replay probe. All seven workloads
passed integrity, corrupt-block rejection, exact archived replay, fixture
last-batch replay, grant revocation, owner-only database files, and final WAL
truncation. `payload-heavy` fails **only** the size gate and reports an honest
unsupported attached-payload blocker: 4,000 rows / 16,480,000 stored raw bytes
remain in the candidate `d14_payloads` table because D04/D10 metadata archiving
does not archive attached telemetry payload text. Its 30% budget is 8,187,494
bytes; remaining unsupported payload bytes alone exceed that budget. This failed
evidence is preserved, not pruned or hidden.

## Supported reclamation accounting

Reclamation is the test-only `archive_lab_composition::d14_supported_reclamation`
lifecycle on a copied sealed archive. It reported `supported_lifecycle=true`,
`offline_vacuum_into_substitute=false`, `sidecars_once=true`,
`all_files_in_final_layout_counted=3`, `reader_interference_accounted=true`,
owner-only permissions, verified logical equivalence and integrity, and
active-reader rejection with bytes unchanged. Every final file (main, SHM,
lock sidecar) is counted once; WAL/journal are included when present and are
zero at rest after truncation. Peak disk and write cost are conservative sums
including the sealed before layout, candidate projection copy, WAL/sidecar
traffic, and cutover; they are lifecycle cost, not just the final file size.
Large's peak is 1,551,274,456 bytes and conservative writes are 1,197,064,664
bytes — roughly 2.03× and 1.56× its baseline allocated size — because the
supported path holds the baseline plus candidate projection concurrently. That
cost is a material limitation for rollout, even where final reclamation fits.

## Bounded reads and limits

Pinned D13 limits were not relaxed: sparse locator work 536, SQLite VM steps
65,536, measured pager ceiling 4,096, max decoded records 512, max decoded
bytes 4,194,304, max block reads 32, max candidate keys 4,096, directory page
8, directory entries 1,024, overlap blocks 16, latest-revision rows 16,
authorized owners 256; continuous locator 136, pager 2,048, block reads 16 (other
limits shared). The approved page shape is `limit=16`,
`latest_revision_only=true`; no variant may silently replace it.

Every candidate read page completed (`coverage=complete`) and stayed within the
pinned limits. The worst observed page was telemetry-heavy `session-0000` with
2 block reads, 244 decoded records, 194,518 decoded bytes, 48 pager
acquisitions, 30 locator work units, and 464 VM steps. Large was 1 block read,
116 decoded records, 77,841 decoded bytes, 25 pager acquisitions, 23 locator
work units, 242 VM steps. Payload-heavy's metric owner has zero fixture rows
and returned zero observations with zero block reads while the span owner
returned the approved 16-row page. All sparse/continuous pages passed.

## Named test evidence and failing controls

Commands ran in `/tmp/opencode/wt-v2-d14` with
`CARGO_TARGET_DIR=/tmp/opencode/target-d14` unless noted. Exact captured
counts from the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture` | PASS | 20 passed, 0 failed, 2 ignored (the two ignored tests are the full research-candidate runner and preserved V5 comparison runner), 496 filtered. Includes all four named D14 groups: `v2_d14_atomic`, `v2_d14_parity`, `v2_d14_cost`, `v2_d14_decision`. |
| `cargo test --locked -p agenturm-store --test v2_d04_compactor` | PASS | 28 passed, 0 failed. |
| `cargo test --locked -p agenturm-store` | PASS | 808 passed, 0 failed, 10 ignored across 22 test binaries; 0 doc-tests. |
| `python3 -m unittest scripts/test_v2_d08_archive_gate.py` | PASS | 21 tests passed (15 existing D08 tests + 6 D14 gate tests). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS | Strict workspace Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |
| `python3 scripts/storage_v2_archive_gate.py --d14-evidence /tmp/opencode/d14-out-16c173c4/d14-evidence.json --artifact-root /tmp/opencode/d14-out-16c173c4` | expected FAIL | Structure/artifacts accepted; overall FAIL because payload-heavy fails and bounds remain BLOCKED. |

Named test coverage:

- **`v2_d14_atomic`** (6 tests including child-process helpers): real
  child-process kills at D04 block insert, locator update, hot delete, and
  post-commit boundaries recover exact rollback or commit; reclamation fault
  injection (`BeforeCutover`, `AfterCutoverCommit`), insufficient-space
  preflight with unchanged bytes, and process kills during reclamation staging
  and WAL-growing publication recover on retry and verify. Failing controls
  assert rejected reclamation preserves the sealed archive.
- **`v2_d14_parity`** (2 tests): V1 pages equal the archived candidate for all
  revisions, latest-only revisions, archived-only sessions, mixed hot/archived
  states, checkpoint/copy/reopen restored stores, and denied wrong access-domain
  scopes (denied before block reads, zero block/decoded work). The preserved V5
  parity test still passes.
- **`v2_d14_cost`** (8 tests): accepts complete evidence and rejects missing
  sidecar roles, skipped fixtures, incomplete accounting, mixed candidate SHAs,
  omitted payload failure, skipped reclamation fields, missing work-summary
  separation evidence, unapproved read page shape, and missing/wrong fixture row
  expectations. The D04 linear compaction control measures progress ticks in
  the bounded four-digit range on the tiny fixture (`v2_d14_cost_compaction_progress_ticks`
  printed 5,509 before the final clippy-only head; behavior unchanged).
- **`v2_d14_decision`** (4 tests): promotion is rejected when safety proof or
  supported bounds are blocked, when measured evidence has blocked safety and
  bounds, when pager/decode bounds are only measured ceilings, or when the size
  gate fails/workloads are incomplete. Synthetic promotable controls demonstrate
  the decision path can only promote with complete proofs and passing size.
- Python D14 gate tests reject missing sidecar roles/skipped workload, mixed
  candidate SHAs, omitted payload failure/overclaims, wrong fixture row
  expectations, tampered/missing artifacts, and accept structurally honest
  failing evidence while reporting overall FAIL.

Earlier failed V5-candidate and pre-fix execution evidence under
`/tmp/opencode/d14-out-*` and qualification logs was preserved locally during
iteration; none of it was substituted for the current SHA-bound evidence.

## Decision and handoff

`format_decision.decision = DO_NOT_PROMOTE`: `size_gate_status = FAIL`,
`safety_proof_status = BLOCKED`, `strict_pager_runtime_bound = BLOCKED`,
`decode_memory_bound = BLOCKED`. The overall D14 gate is **FAIL** because the
payload-heavy workload fails and because measured pager/decode ceilings are not
hard runtime proofs. No format promotion, production wiring, migration, public
API, or permission change is proposed.

Limitations and unresolved risks:

- Payload-heavy remains blocked by unsupported hot attached telemetry payload
  bytes; archiving payload text is a future format/ownership decision and is not
  faked or pruned here.
- Supported reclamation temporarily needs roughly the baseline + candidate
  projection on disk (large peak 1.55 GB, writes 1.20 GB); free-space preflight
  rejects unsafe runs but this is a real rollout cost.
- D10 `InlineReplay` exact lookup scans at most 256 owner blocks; this is a
  candidate bound, not a production format guarantee. Large currently has
  8,001 owner blocks across sessions, and the exact replay probe only targets
  its owner's block.
- Pager/D13 ceilings and decode-memory bounds are measured, not hard runtime
  bounds; D08 named safety proofs remain separately blocked.
- Candidate work-summary tables are omitted from the research schema; the V5
  comparison arm retains its historical work-summary separation behavior.
- Reclamation helper is in the test-only `archive_lab` composition; the existing
  production `physical_compaction` path intentionally rejects candidate schema
  version `36` (not supported by production `SCHEMA_VERSION=35`) and was not
  changed.

Next step: accept this honest D14 evidence decision (no format promotion), then
address attached payload archival ownership and hard runtime-bound proof gaps
in follow-up tickets before any candidate can be promoted.
