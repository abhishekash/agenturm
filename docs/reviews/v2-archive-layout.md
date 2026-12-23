# D14 archive layout decision: D10/D11 research candidate

**Status: seven unpruned workloads attempted; six pass the 30% physical
reclamation size gate, payload-heavy fails honestly with an owner/architecture
decision blocker for attached telemetry payload ownership, and format promotion
is DO_NOT_PROMOTE.** Strict pager runtime bounds, decode-memory proof, and the
separately blocked D08 safety proof suite remain **BLOCKED**. The frozen V5
`CompactStore` comparison arm is preserved, but V5 is not the archive candidate.
This work is test-only/prototype; it adds no production schema, migration,
format allocation, public API, or permission change and does not promote V5.
All runs used isolated synthetic homes only.

## Candidate and scope

- Ticket: `agenturm-acy.4.18` (D14).
- Base SHA: `3210add0cfbd7c5c70f8c3f2bc166c2998177eda`.
- Branch: `v2/D14` in `/tmp/opencode/wt-v2-d14`.
- Evidence implementation head: `eb92b05656fb5489ba3c35c3bb13dc34138a4507`
  (`fix(storage): correct D14 candidate latest-revision, replay and recovery semantics`).
  Evidence was rerun on this head after PR review fixes; the earlier
  `16c173c4` evidence and failed runs remain preserved at `/tmp/opencode/d14-out-*`.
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
- Evidence artifacts: `/tmp/opencode/d14-out-eb92b056/d14-evidence.json`,
  `d14-attestation.json`, `checksums.json`, and the sealed/reclaimed `work/`
  layouts. The evidence binds seed `35035`, candidate SHA `eb92b056...`, and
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
| tool-heavy | PASS | 4,904 | 12,857,344 (12,857,344) | 13,033,472 (13,033,472) | 2,711,552 (2,711,552) | 21.08% | 28,794,224 | 23,764,336 | 10,354,688 | 40,762,368 |
| tiny | PASS | 281 | 983,040 (983,040) | 811,008 (811,008) | 253,952 (253,952) | 25.83% | 1,877,296 | 1,697,072 | 589,824 | 3,514,368 |
| standard | PASS | 4,564 | 15,273,984 (15,273,984) | 14,479,360 (14,479,360) | 2,682,880 (2,682,880) | 17.56% | 31,657,160 | 25,095,368 | 11,829,248 | 45,280,768 |
| large | PASS | 402,604 | 765,063,168 (765,050,880) | 715,272,192 (715,264,000) | 120,483,840 (120,479,744) | 15.74% | 1,551,713,520 | 1,197,757,680 | 594,817,024 | 2,235,232,768 |
| telemetry-heavy | PASS | 73,006 | 189,624,320 (189,624,320) | 335,937,536 (335,937,536) | 19,402,752 (19,398,656) | 10.23% | 691,387,232 | 413,514,592 | 316,571,648 | 1,049,837,568 |
| payload-heavy | FAIL | 17,905 | 27,291,648 (27,291,648) | 27,242,496 (27,242,496) | 20,545,536 (20,541,440) | 75.28% | 75,146,632 | 109,397,384 | 6,733,824 | 85,165,568 |
| long-id | PASS | 17,290 | 82,382,848 (82,382,848) | 111,513,600 (111,513,600) | 3,395,584 (3,395,584) | 4.12% | 226,442,520 | 124,984,600 | 108,150,784 | 348,512,768 |

Workload observations: tool-heavy 20,000 (A01 projection digest
`dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37`); tiny
1,000; standard 20,000; large 1,000,000; telemetry-heavy 150,000;
payload-heavy 8,000 (4,000 payloads, 16,384,000 payload text bytes / 16,480,000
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

## Attached telemetry payload ownership blocker (agenturm-acy.4.9.1)

Ticket `agenturm-acy.4.9.1` ([D08R-blocker], branch `v2/d08r-payload`, base
`cba82457b1782ebf7124de620917e136e08c332b`) investigated whether a test-only
research candidate can archive the attached telemetry payload rows under the
A06 compact SQLite + bounded in-store Zstd block model while preserving
source/event/revision/digest/grant/slot/correction semantics, exact replay,
bounded reads, backup/restore, and supported reclamation. The result is a
blocked owner/architecture decision, not an implementation: no candidate format,
compaction behavior, threshold, fixture, schema, or evidence was changed in this
ticket.

Measured facts from the preserved payload-heavy evidence and baseline database
(`/tmp/opencode/d14-out-eb92b056/`):

- The baseline has 4,000 attached payload rows (2,000 each for
  `otlp.storage-a` and `otlp.storage-b`). Each row stores 4,096 payload text
  bytes as JSON (`input` and `output` are each 2,048 lowercase hex characters)
  in a 4,120-byte `payload_json` value. Total payload text is 16,384,000 bytes;
  stored JSON is 16,480,000 bytes.
- The fixture generates each field from `shake256(..., 1024)` hex-encoded,
  which has 4 bits of entropy per hex character. A lossless representation of
  one row therefore needs at least 2,048 bytes (1,024 bytes per field), and
  retaining all 4,000 source-scoped rows needs at least **8,192,000 payload
  bytes** before any block frame, directory, mapping, metadata observation, or
  SQLite page overhead. Zstd or any other lossless codec cannot compress below
  that entropy bound; framing only adds bytes.
- The baseline allocated size is 27,291,648 bytes, so the fixed 30% budget is
  `floor(27,291,648 * 30 / 100) = 8,187,494` bytes. The per-source payload
  entropy floor alone exceeds the budget by 4,506 bytes. In addition, the
  existing mandatory metadata observations and candidate tables occupy about
  2,068,480 raw bytes in the reclaimed payload-heavy database (excluding
  `d14_payloads`): `d10_compact_blocks` is 1,642,496 bytes and
  directory/admission/schema pages account for 425,984 bytes. With that
  metadata representation, retaining payload content per source needs at least
  **10,260,480 raw bytes** (~37.6% of baseline) before any payload-block headers
  or mapping indexes, making the 30% gate unattainable for the current ownership
  model.
- The 4,000 rows contain only 2,000 distinct `(input, output)` pairs because
  both OTLP sources carry identical payload text for the same fixture index.
  Cross-source content sharing would collapse unique payload entropy to
  4,096,000 bytes (2,000 x 2,048), giving a provisional shared lower bound near
  6,164,480 raw bytes plus payload mapping/index and frame overhead, which could
  plausibly fit under 8,187,494. However, the current D10/D11 grant model binds
  each compact block to one `source_id`, `access_domain`, `grant_binding`, and
  owner. Sharing payload content across source grants changes block ownership,
  grant isolation and revocation, exact-replay lookup, reclamation reference
  accounting, and backup/restore integrity semantics. The candidate also has no
  payload archival read path or payload content-observation kind mapping; a
  test-only payload format would have to define these contracts explicitly.

Decision requested from the format/security owner:

1. Approve (or reject) cross-source shared payload content storage for a
   test-only research candidate, specifying the grant-isolation rule for a
   shared content block and the ownership/reference-counting rules for
   revocation, reclamation, exact replay, and backup/restore; or
2. Confirm that per-source lossless payload retention is mandatory and that the
   30% gate must therefore remain honestly FAIL/blocked for payload-heavy,
   reporting overage/backpressure without dropping records or advancing
   rejected checkpoints.

Changing the threshold, pruning payload rows, changing the fixture's shared
payload values, or treating unarchived payload bytes as reclaimed would be
invalid evidence and was not done. This ticket intentionally leaves the
candidate code and the preserved payload-heavy failure unchanged pending that
decision.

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
Large's peak is 1,551,713,520 bytes and conservative writes are 1,197,757,680
bytes — roughly 2.03× and 1.57× its baseline allocated size — because the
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
pinned limits. The worst observed page by block reads and decoded records was
telemetry-heavy `session-0000`: 2 block reads, 244 decoded records, 194,518
decoded bytes, 65 pager acquisitions, 47 locator work units (including 17
latest-revision probes with 0 extra index rows), and 685 VM steps. The
long-id session page had the largest decoded bytes, 210,636 across 1 block
(100 records, 50 pager acquisitions, 39 locator work units, 427 VM steps). The
highest VM steps observed was telemetry-heavy's metric-owner page: 1,423 VM
steps, 1 block read, 40 decoded records, 45,740 decoded bytes, 45 pager
acquisitions, and 40 locator work units. Large was 1 block read, 116 decoded
records, 77,841 decoded bytes, 59 pager acquisitions, 40 locator work units,
and 463 VM steps. Payload-heavy's metric owner has zero fixture rows and
returned zero observations with zero block reads while the span owner returned
the approved 16-row page (2 block reads, 40 decoded records, 32,576 decoded
bytes). All sparse/continuous pages passed.

## Named test evidence and failing controls

Commands ran in `/tmp/opencode/wt-v2-d14` with
`CARGO_TARGET_DIR=/tmp/opencode/target-d14` unless noted. Exact captured
counts from the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture` | PASS | 23 passed, 0 failed, 2 ignored (the two ignored tests are the full research-candidate runner and preserved V5 comparison runner), 502 filtered. Includes all four named D14 groups: `v2_d14_atomic`, `v2_d14_parity`, `v2_d14_cost`, `v2_d14_decision`. |
| `cargo test --locked -p agenturm-store --test v2_d04_compactor` | PASS | 28 passed, 0 failed. |
| `cargo test --locked -p agenturm-store` | PASS | 852 passed, 0 failed, 11 ignored across 22 test binaries and 0 doc-tests. |
| `python3 -m unittest scripts/test_v2_d08_archive_gate.py` | PASS | 21 tests passed (15 existing D08 tests + 6 D14 gate tests). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS | Strict workspace Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |
| `cargo test --release --locked -p agenturm-store --lib archive_lab_composition::v2_d14_full_qualification_runner -- --ignored --nocapture` | PASS (runner) | All seven unpruned workloads ran on `eb92b056` with seed `35035`; 6 PASS, payload-heavy honest FAIL; evidence written to `/tmp/opencode/d14-out-eb92b056` (536.71 s). |
| `python3 scripts/storage_v2_archive_gate.py --d14-evidence /tmp/opencode/d14-out-eb92b056/d14-evidence.json --artifact-root /tmp/opencode/d14-out-eb92b056` | expected FAIL | Structure/artifacts accepted; overall FAIL because payload-heavy fails and bounds remain BLOCKED. |

Named test coverage:

- **`v2_d14_atomic`** (8 tests including child-process helpers): real
  child-process kills at D04 block insert, locator update, hot delete, and
  post-commit boundaries recover exact rollback or commit; reclamation fault
  injection (`BeforeCutover`, `AfterCutoverCommit`), insufficient-space
  preflight with unchanged bytes, and process kills during reclamation staging
  and WAL-growing publication recover on retry and verify. Candidate controls
  verify hot-payload attributes and source-key binding in integrity, reject a
  tampered hot exact-replay payload by digest before deserialization, and
  recover an interrupted compaction journal on `CandidateStore::open_existing`.
  Failing controls assert rejected reclamation preserves the sealed archive.
- **`v2_d14_parity`** (3 tests): V1 pages equal the archived candidate for all
  revisions, latest-only revisions, archived-only sessions, mixed hot/archived
  states, checkpoint/copy/reopen restored stores, and denied wrong access-domain
  scopes (denied before block reads, zero block/decoded work). The new
  latest-revision edge test forces page size 1 across corrections, varying
  timestamps, and worker/turn filters and requires global visible-max-revision
  semantics independent of filtering and timestamp encounter order. The
  preserved V5 parity test still passes.
- **`v2_d14_cost`** (8 tests): accepts complete evidence and rejects missing
  sidecar roles, skipped fixtures, incomplete accounting, mixed candidate SHAs,
  omitted payload failure, skipped reclamation fields, missing work-summary
  separation evidence, unapproved read page shape, and missing/wrong fixture row
  expectations. The D04 linear compaction control measures progress ticks in
  the bounded four-digit range on the tiny fixture (`v2_d14_cost_compaction_progress_ticks`
  printed 5,509 on the final head).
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
  bytes. As quantified in the ownership blocker section, per-source lossless
  retention has an 8,192,000-byte payload entropy floor, already above the
  8,187,494-byte budget; only cross-source sharing or an explicit acceptance of
  the overage can satisfy the 30% gate, and that decision is not approved here.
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
obtain the format/security owner decision on cross-source attached payload
storage versus mandatory per-source overage (agenturm-acy.4.9.1), and address
hard runtime-bound proof gaps in follow-up tickets before any candidate can be
promoted.
