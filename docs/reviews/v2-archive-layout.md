# D14 archive layout decision: D10/D11 research candidate

**Current disposition (2026-12-24):** exact code candidate `1d06d794cf290b2f0d3e84e14553c6f1dedad72f` was fully measured in `/tmp/opencode/d08r-integrity-1d06d794/`; it is tree-equivalent to PR #695’s squash merge/current `origin/main=3bcfa01dcbe8aa0f0b0988e5c38a50e2dfaa4d7c`. The seven-profile runner completed in 2,301.77 s with harness exit 0, but D14 is **OVERALL FAIL**: payload-heavy is 83.971184% (22,917,120 / 27,291,648 B) against the unchanged 30% allocated-byte ceiling. Attestation is **FAIL** and promotion is **DO_NOT_PROMOTE**. Candidate-bound D08R proof suite is 24/0/3 ignored with all expected tests present; A03/A04/D07 and isolated pager/decode markers pass, but production strict pager/decode remain **BLOCKED**, `production_safety=false`. All 87 checksum entries independently matched path, raw size, allocated size and SHA-256, with no missing, mismatched, unlisted or stale files. PR #695 was admin-squash-merged at the exact candidate head; all substantive CI passed and release attachment/publication jobs were skipped. No production schema, migration, API, permission, default path, retention policy or threshold changed. All runs use isolated synthetic homes.

**Current integrity follow-up (2026-12-24):** PR #695 merged test-only commit `1d06d794cf290b2f0d3e84e14553c6f1dedad72f`, adding explicit cross-map duplicate exact-key rejection to `check_integrity_inner`; D08R proof inventory is 24 tests. Validation passed D08R 24/0/3 ignored, D14-cost 10/0, Python D08 gate 23/23, full store 562/0/13 ignored plus integration binaries, and strict workspace Clippy/fmt/diff. The full D14 run’s payload-heavy FAIL and exact evidence are detailed below. This guard changes no size, production safety, or promotion policy.

Historical sections below are tied to their named candidate SHA and snapshot. Earlier `35fbbf2`, `ece9b528`, `b794780a`, and completed `3990e434` results are not the current run.

**Candidate read-safety follow-up:** [route reconciliation and bounded-read regressions](v2-d08r-read-safety.md) (also [offline HTML](v2-d08r-read-safety.html)). The candidate proof inventory is now 26; the 24-test inventory below belongs to the last full D14 run, not to this follow-up. The full footprint and production-safety gates remain unchanged.

## Latest exact-tree D14 run (`1d06d794`, measurement FAIL; 2026-12-24)

The full ignored runner used candidate `1d06d794cf290b2f0d3e84e14553c6f1dedad72f` and attempted all seven unpruned workloads. Command:
`AGENTURM_D14_OUTPUT_DIR=/tmp/opencode/d08r-integrity-1d06d794 cargo test --locked -p agenturm-store --lib v2_d14_full_qualification_runner -- --ignored --nocapture --test-threads=1`.
It completed in 2,301.77 s with harness exit 0. `d14-evidence.json` reports `overall_size_gate_status=FAIL`; `d14-attestation.json` reports `status=FAIL` and `decision=DO_NOT_PROMOTE`. The tested code tree matches PR #695’s squash merge/current main `3bcfa01dcbe8aa0f0b0988e5c38a50e2dfaa4d7c`.

| Profile | Allocated archive / baseline | Remaining | Size gate |
|---|---:|---:|---|
| tool-heavy | 3,641,344 / 12,857,344 B | 28.321121% | PASS |
| tiny | 294,912 / 983,040 B | 30.000000% | PASS (inclusive boundary) |
| standard | 3,420,160 / 15,273,984 B | 22.392062% | PASS |
| large | 150,593,536 / 765,059,072 B | 19.683910% | PASS |
| telemetry-heavy | 23,367,680 / 189,624,320 B | 12.323145% | PASS |
| payload-heavy | 22,917,120 / 27,291,648 B | 83.971184% | FAIL |
| long-id | 4,153,344 / 82,382,848 B | 5.041515% | PASS |

Payload-heavy exceeds the fixed 8,187,494 B budget by 14,729,626 B. Post-compaction payload accounting is complete: 4,000 rows, 4,000 history-sequence bindings and 4,000 archive locators; `admission.payload_rows=4000`. `admission.payload_bytes=16,384,000` is raw UTF-8 input text, while `payload_table.raw_bytes=16,480,000` is canonical uncompressed JSON (96,000 B serialization overhead). JSON bytes are required to be at least the text-byte lower bound, not equal. Compressed frames total 8,809,262 B; table/index allocation is 18,726,912 + 626,688 = 19,353,600 B; full gate allocation is 22,917,120 B. There are 401 locator maps (617,808 compressed map bytes; 1,871,872 allocated map bytes), zero unbound payload rows and zero unsupported hot payload rows. The new map record-count/header integrity proof is in the candidate suite.

The D08R proof suite is PASS (24 passed / 0 failed / 3 intentionally ignored, all expected tests present), including `v2_d08r_integrity_rejects_duplicate_exact_key_across_blocks`. A03/A04/D07, candidate decode-memory probe and isolated exact-pager-cap marker pass. They do not prove production enforcement: outer `strict_pager_runtime_bound=BLOCKED`, `decode_memory_bound=BLOCKED`, `production_safety=false`; sampled pager negative control is `unsafe_resume`, overshoot=1. The exact size gate remains FAIL and no promotion is allowed.

Independent checksum audit of `/tmp/opencode/d08r-integrity-1d06d794/checksums.json` recomputed all 87 unique entries: 0 missing, 0 size/allocation/SHA mismatches, 0 unlisted or stale paths. Manifest self-hash is intentionally omitted to avoid recursive hashing.

## Previous corrected-candidate D14 run (`3990e434`, measurement FAIL; 2026-12-24)

The full ignored runner was run on exact clean candidate
`3990e434a685fae1273cf110250cc782811fe7a6`:
`AGENTURM_D14_OUTPUT_DIR=/tmp/opencode/d08r-size-3990e434 cargo test --locked
-p agenturm-store --lib v2_d14_full_qualification_runner -- --ignored
--nocapture --test-threads=1`. It attempted all seven unpruned workloads and
completed in 2,248.98 s (harness exit 0); this is not qualification.
`d14-evidence.json` reports `overall_size_gate_status=FAIL` and
`d14-attestation.json` reports `status=FAIL`, `decision=DO_NOT_PROMOTE`.

| Profile | Allocated archive / baseline | Remaining | Size gate |
|---|---:|---:|---|
| tool-heavy | 3,641,344 / 12,857,344 B | 28.321121% | PASS |
| tiny | 294,912 / 983,040 B | 30.000000% | PASS (inclusive boundary) |
| standard | 3,420,160 / 15,273,984 B | 22.392062% | PASS |
| large | 150,593,536 / 765,054,976 B | 19.684015% | PASS |
| telemetry-heavy | 23,367,680 / 189,624,320 B | 12.323145% | PASS |
| payload-heavy | 22,917,120 / 27,291,648 B | 83.971184% | FAIL |
| long-id | 4,153,344 / 82,382,848 B | 5.041515% | PASS |

Payload-heavy exceeds the fixed 8,187,494 B budget by 14,729,626 B. The
post-compaction table reports 4,000 rows, exactly matching
`admission.payload_rows=4000`; it has 4,000 history-sequence bindings and 4,000
archive locators. `admission.payload_bytes=16,384,000` is raw UTF-8 text, while
`payload_table.raw_bytes=16,480,000` is canonical uncompressed JSON with
serialization overhead (a 96,000 B difference). Serialized JSON is required to
be at least the raw-text lower bound, not equal. Compressed frames total
8,809,262 B; table/index allocation is 18,726,912 + 626,688 = 19,353,600 B;
full archive allocation is 22,917,120 B. The run reports 401 locator maps,
617,808 compressed map bytes, 1,871,872 allocated map bytes, zero unsupported
hot payload rows/bytes, and `measurement_stage=post_compaction`.

The corrected Rust/Python validators enforce row equality, the raw-text byte
lower bound, and locator-map `record_count` equality with the D10 header. The
candidate-bound D08R proof suite is 23 passed / 0 failed / 3 intentionally
ignored; all expected tests are present, including map-count tamper coverage.
A03/A04/D07 pass and the isolated decode marker passes. However,
`strict_pager_runtime_bound=BLOCKED` (sampled `unsafe_resume`, overshoot=1),
`decode_memory_bound=BLOCKED`, and `production_safety=false`; the passing
candidate-bound test marker does not establish production safety.

Independent checksum audit of `/tmp/opencode/d08r-size-3990e434/checksums.json`
recomputed all 87 unique entries: 0 missing, 0 size/allocation/SHA mismatches,
0 unlisted or stale paths. Manifest self-hash is intentionally omitted.

## Prior report-corrected D14 run (`b794780a`, measurement FAIL; gate gap fixed in 3990e434)

The full ignored runner attempted all seven unpruned workloads against exact
candidate `b794780a410b6256d867c87ade2e5f6c9179eae5` in
`/tmp/opencode/d08r-size-b794780a/`. Harness exit was 0 after 2,253.91 s; this
is not qualification. `d14-attestation.json` is `FAIL` and `DO_NOT_PROMOTE`.
An independent checksum audit recomputed every listed SHA-256, raw size and
allocated size: 87 unique entries, 0 missing, 0 mismatches, 0 unlisted files;
the manifest self-hash is intentionally omitted.

| Profile | Allocated archive / baseline | Remaining | Size gate |
|---|---:|---:|---|
| tool-heavy | 3,641,344 / 12,857,344 B | 28.321121% | PASS |
| tiny | 294,912 / 983,040 B | 30.000000% | PASS (inclusive boundary) |
| standard | 3,420,160 / 15,273,984 B | 22.392062% | PASS |
| large | 150,593,536 / 765,054,976 B | 19.684015% | PASS |
| telemetry-heavy | 23,367,680 / 189,624,320 B | 12.323145% | PASS |
| payload-heavy | 22,917,120 / 27,291,648 B | 83.971184% | FAIL |
| long-id | 4,153,344 / 82,382,848 B | 5.041515% | PASS |

Payload-heavy has 4,000 admitted/retained rows and 4,000 history-sequence and
archive-locator bindings. `admission.payload_bytes=16,384,000` counts raw UTF-8
text; `payload_table.raw_bytes=16,480,000` counts canonical uncompressed JSON
including serialization overhead. These are different metrics, not a byte-count
mismatch. Compressed frames total 8,809,262 B. Table/index allocation is
18,726,912 + 626,688 = 19,353,600 B; full archive allocation is 22,917,120 B
against the fixed 8,187,494 B budget, over by 14,729,626 B. The observed b794 data retention is complete, but its validator did not require
final rows to equal independent `admission.payload_rows`, leaving a
gate-completeness hole. The correction is committed as
`3990e434a685fae1273cf110250cc782811fe7a6` and the corrected exact-candidate
run above confirms 4,000/4,000 rows plus the JSON-byte lower-bound invariant.
Rust/Python regressions cover self-consistent row deletion, byte lower-bound and
map-count tampering. Validation passed D14-cost 10/10, D08R 23/0/3 ignored,
Python gate 23/23, full store 561/0/13 ignored with all integration binaries,
strict workspace Clippy, fmt and diff.

D08R evidence on b794: proof suite 22/0/3 ignored with expected inventory
complete; A03/A04/D07 pass and isolated decode probe passes. Production strict
pager/decode remain BLOCKED (`unsafe_resume`, overshoot=1),
`production_safety=false`, attestation FAIL and `DO_NOT_PROMOTE`.

## Historical first full locator-map D14 run (diagnostic only, `ece9b528`, 2026-12-24)

The ignored full-run harness completed all seven unpruned workloads in
`/tmp/opencode/d08r-size-ece9b528/` (`d14-evidence.json`, `d08r-evidence.json`,
`d14-attestation.json`, `checksums.json`). Candidate SHA in all evidence files
is `ece9b5289b9624ba0301e46f9323fc7e7d651129`; harness exit was 0, but D14
attestation and overall size gate are **FAIL**. A read-only parent audit
verified all 87 manifest entries by path, raw bytes, allocated bytes and SHA-256
(87 actual files, 0 missing, 0 mismatches, 0 unlisted).

| Profile | Allocated archive / baseline | Remaining | Size gate |
|---|---:|---:|---|
| tool-heavy | 3,641,344 / 12,857,344 B | 28.32% | PASS |
| tiny | 294,912 / 983,040 B | 30.00% | PASS (inclusive boundary) |
| standard | 3,420,160 / 15,273,984 B | 22.39% | PASS |
| large | 150,593,536 / 765,054,976 B | 19.68% | PASS |
| telemetry-heavy | 23,367,680 / 189,624,320 B | 12.32% | PASS |
| payload-heavy | 22,913,024 / 27,291,648 B | 83.95% | FAIL |
| long-id | 4,153,344 / 82,382,848 B | 5.04% | PASS |

Payload-heavy retained 4,000 rows, 16,480,000 uncompressed bytes and 8,809,262
compressed-frame bytes. Final DB inspection found 4,000/4,000 `d14_payloads`
rows bound to block/ordinal across 401 `d14_locator_maps` (617,808 compressed
map bytes; 1,847,296 allocated map-table bytes), with 0 hot rows. Full allocation
22,913,024 B exceeds the fixed 8,187,494 B budget by 14,725,530 B. The total
allocation and FAIL gate are correct; however, the report’s payload table/index
breakdown was captured before compaction and is not final-state attribution.
API-label and post-compaction accounting corrections were committed in
`323a50866255506fb902d59d257f3c5853f26f2f` and were exercised by the later
b794 run above. The initial ece9 report is retained as historical evidence.

D08R proof inventory is complete and PASS (22/0/3 ignored); A03/A04/D07 pass.
The isolated decode probe passes its approved test-only bounds, but production
strict pager/decode bounds remain **BLOCKED** (`unsafe_resume`, overshoot=1),
`production_safety=false`, and `DO_NOT_PROMOTE` remains mandatory.

## Historical exact-main requalification before locator-map prototype (35fbbf2, 2026-12-23)

- Candidate SHA: `35fbbf2fc5e4dd3dc3bc147ca717182279c4fb05`.
- Evidence directory: `/tmp/opencode/d08r-post-gate-35fbbf2/`; files
  `d14-evidence.json`, `d08r-evidence.json`, `d14-attestation.json`,
  `checksums.json`. Harness exit code was 0; an independent read-only audit
  (workflow `01eb9798-09e7-40d9-998f-c0fdb11a6e65`, child
  `15e27be2-ab97-4768-a400-2b3787c5854c`) verified all **87/87** listed
  checksums. The audit briefly created seven unlisted zero-byte
  `history.sqlite-wal` files after manifest generation; after verifying they
  were task-generated, unlisted, empty and unused, they were removed. The final
  evidence tree again contains 87 files and the manifest is exhaustive. No
  listed evidence artifact changed. Harness success is not qualification success.
- The allocation gate is unchanged: each profile must satisfy
  `archive_allocated_bytes * 100 <= baseline_allocated_bytes * 30`; no
  averages, fixture pruning, free-page discounts or threshold changes.

| Profile | Raw remaining | Allocated remaining | Allocated archive / baseline | Size gate |
|---|---:|---:|---:|---|
| tool-heavy | 44.409047% | 44.409047% | 5,709,824 / 12,857,344 B | FAIL |
| tiny | 42.083333% | 42.083333% | 413,696 / 983,040 B | FAIL |
| standard | 37.168142% | 37.168142% | 5,677,056 / 15,273,984 B | FAIL |
| large | 35.524146% | 35.524301% | 271,781,888 / 765,059,072 B | FAIL |
| telemetry-heavy | 30.160925% | 30.163085% | 57,196,544 / 189,624,320 B | FAIL |
| payload-heavy | 83.791085% | 83.806093% | 22,872,064 / 27,291,648 B | FAIL |
| long-id | 19.827972% | 19.827972% | 16,334,848 / 82,382,848 B | PASS |

Payload-heavy retained all 4,000 rows: 16,480,000 uncompressed B and 8,809,262
compressed-frame B. `d14_payloads` plus its index occupies 19,353,600 B;
metadata-only footprint is 3,870,720 B. Full allocation is 22,872,064 B against
the fixed 8,187,494 B budget (14,684,570 B over); unsupported-hot rows/bytes
are zero. The owner decision in `.4.9.1` rejects cross-source sharing and
permits only per-source, explicitly granted test-candidate compression. The
payload-heavy case remains a documented **non-PASS** exception; the aggregate
D14 result remains FAIL.

Candidate-bound proof results: A03/A04/D07, grant-revocation and backup/restore
markers pass; the proof inventory is complete (21/0/3). Isolated decoder probe
and exact pager accounting/cap pass only in their test-only qualification
scope. Production strict pager/decode bounds remain **BLOCKED**; sampled pager
resume was `unsafe_resume`, overshoot=1. The D14 attestation remains **FAIL**,
with `production_safety=false` and `DO_NOT_PROMOTE`.

### Read-only SQLite `dbstat` attribution

The reclaimed main database has zero freelist pages. `unused` bytes below are
unoccupied space inside B-tree pages, not free pages or savings; the physical
gate also includes the 32,768-byte SHM sidecar.

| Profile | `d10_compact_blocks` | `d14_inline_keys` | `d14_inline_keys_by_block` | `d14_payloads` | Main DB pages |
|---|---:|---:|---:|---:|---:|
| tool-heavy | 2,465,792 B | 2,285,568 B | 708,608 B | — | 5,677,056 B |
| tiny | 126,976 B | 114,688 B | 40,960 B | — | 380,928 B |
| standard | 2,461,696 B | 2,281,472 B | 708,608 B | — | 5,644,288 B |
| large | 116,310,016 B | 115,494,912 B | 35,799,040 B | — | 271,745,024 B |
| telemetry-heavy | 18,481,152 B | 24,944,640 B | 12,845,056 B | — | 57,159,680 B |
| payload-heavy | 1,642,496 B | 1,220,608 B | 581,632 B | 18,440,192 B | 22,835,200 B |
| long-id | 2,641,920 B | 7,450,624 B | 5,484,544 B | — | 16,302,080 B |

This identifies a layout-research lead, not permission to delete an index.
`d14_inline_keys` carries both event and record digests used for exact replay,
conflict checks and revoked-grant isolation. Any compact replacement must
preserve those semantics, recovery and all candidate read limits before size
savings can be credited. Payload-heavy `d14_payloads` has 8,398,910 B of
`dbstat` unused-page space and a 524,288 B `d14_payloads_by_request` index;
these values alone do not prove a safe repacking strategy.

### Current prototype revision and report status

Canonical P0 redesign issue: `agenturm-acy.4.9.3`. Prototype code commit
`bba7b97b` adds D14 test schema `1403`, compressed digest-bound
`d14_locator_maps`, and D10 external-locator frame flag `2`. Report correction
`323a50866255506fb902d59d257f3c5853f26f2f` fixes the `ExternalInlineReplay`
label and captures payload table/index allocation after compaction. The
admission-gate correction is committed as
`3990e434a685fae1273cf110250cc782811fe7a6`; exact full-run results are above.
Worktree `/tmp/opencode/wt-v2-d08r-admission-count-35fbbf2` is clean at that
candidate SHA; no PR has been opened yet.

Validation on the corrected candidate: D14-cost 10/10, D08R 23/0/3 ignored,
Python D08 gate 23/23, full `agenturm-store` 561/0/13 ignored with all
integration binaries, strict workspace Clippy, fmt and diff. All seven D14
profiles ran; payload-heavy remains FAIL at 83.971184%, and production pager,
decode and safety remain BLOCKED. The exact candidate is **DO_NOT_PROMOTE**.
The next size-design step must reduce the retained per-source payload footprint
without dropping rows, changing the 30% gate, sharing across sources or altering
production paths.

## Historical candidate and scope (eb92b056)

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
- Candidate schema version: test-only `1402` in `v2_d14_candidate.rs` after
  the 4.9.2.2 revocation rework; the D14 qualification evidence at
  `eb92b056` was captured at test-only `1401`; no production migration or
  format version was added.
- Largest frame/codec block: 128 records and 262,144 uncompressed bytes.
- Comparison arm: the V5-composed runner/evidence path remains in
  `composition.rs` as `v2_d14_v5_comparison_runner`; it is not the candidate
  measured by this gate.
- Evidence artifacts: `/tmp/opencode/d14-out-eb92b056/d14-evidence.json`,
  `d14-attestation.json`, `checksums.json`, and the sealed/reclaimed `work/`
  layouts. The evidence binds seed `35035`, candidate SHA `eb92b056...`, and
  every workload to one SHA.

## Historical transactional lifecycle exercised (eb92b056)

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

## Historical gate measurements (eb92b056)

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

## Historical payload ownership analysis before the 2026-12-23 decision (agenturm-acy.4.9.1)

> Superseding owner decision (2026-12-23): reject cross-source payload sharing/dedup; permit only per-source, explicitly granted, test-candidate compression with bounded decoding, integrity, replay, revocation and restore proofs. PR #689 implemented that test-only path. The current exact-main evidence is in “Current exact-main requalification” above and still fails payload-heavy at 83.806093%; no exception is a PASS.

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

Historical decision request (superseded by the 2026-12-23 owner decision):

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

## Historical supported reclamation accounting (eb92b056)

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

## Historical bounded reads and limits (eb92b056)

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

## Historical named test evidence and failing controls (eb92b056)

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

## Historical candidate-bound safety evidence (`agenturm-acy.4.9.2`, prior candidate)

**Status: candidate-bound A03/A04/D07/grant-revocation/backup-restore proofs
pass; the candidate-bound strict pager runtime accounting proof closes in the
4.9.2.1 follow-up; the isolated candidate-bound decoder memory qualification
records PASS under owner decision 2026-12-23 for test-only probe scope, while
the D14 gate's decode-memory bound field, production decode-memory approval,
and D08 safety proof remain BLOCKED.** This is test-only evidence on the
composed D14 candidate; it does not promote V5 or any candidate format and does
not infer production safety from the small probe sample.

### Candidate and scope

- Ticket: `agenturm-acy.4.9.2` (D08R-safety).
- Composed D14 candidate base SHA:
  `cba82457b1782ebf7124de620917e136e08c332b`
  (`test(storage): compose D14 D10/D11 research candidate and supported reclamation (#668)`).
- Branch/worktree: `v2/d08r-safety` in `/tmp/opencode/wt-v2-d08r-safety`.
  Candidate schema was test-only `1401` at this base (raised to `1402` by the
  4.9.2.2 revocation rework below); seed `35035` and pinned D13 limits are
  unchanged.
- Follow-up ticket: `agenturm-acy.4.9.2.1` (D08R-safety-followup), branch
  `v2/d08r-pager` in `/tmp/opencode/wt-v2-d08r-pager`, base
  `f47b9879cd6b1155128406de2932ed7291b27d79`. It changes only test-only candidate
  query measurement/accounting scopes, the fail-closed cursor guard, and the
  isolated pager proof; no threshold, schema, production wiring, public API,
  decode-memory approval, or promotion change was made.
- Decode-memory qualification follow-up: `agenturm-acy.4.9.2` on branch
  `v2/d08r-decode` in `/tmp/opencode/wt-v2-d08r-decode`, base
  `f55d7f03f31f839311129a05fca40001daaa7a2b`. Owner decision **2026-12-23**
  approves inclusive initial qualification ceilings for the isolated decoder
  probe only: `max_peak_requested_bytes=1048576`,
  `max_retained_requested_bytes=524288`, `max_stack_scratch_bytes=32768`, and
  `max_process_peak_kib=65536`. The test-only change is confined to
  `archive_lab/v2_d08r_safety.rs` measurement, controls, and proof assertions;
  no production schema, migration, wiring, public API, gate threshold,
  approval gate field, or promotion change was made. Existing 128-record and
  262,144-byte uncompressed block limits and the strict pager proof remain
  intact.
- Added test-only code: `archive_lab/v2_d08r_safety.rs` (candidate-bound
  proofs), `archive_lab/v2_d08r_pcache.rs` (isolated-child SQLite PCache
  wrapper copied from D13), `archive_lab/v2_d08r_alloc.rs` (tracking allocator
  for decode-memory measurement), `cfg(test)` fault hooks in
  `v2_d14_candidate.rs`, and `pub(super)` reuse of `v2_d14_parity.rs` helpers.
  No production schema, migration, wiring, public API, V5 promotion, gate
  threshold, or D13 limit changed. `lib.rs` remains `forbid(unsafe_code)` for
  production; the test cfg uses `deny(unsafe_code)` with module-local allows
  only in the two new test-only modules that need the PCache FFI wrapper and
  global allocator.

### Candidate-bound proof results

- **A03 parity** (`v2_d08r_a03_candidate_unknown_incomplete_usage_and_batch_boundary_parity`,
  `v2_d08r_a03_candidate_scope_workerless_and_missing_rows_never_leak`):
  unknown/incomplete usage remains distinct from zero (`None` vs `Some(0)`),
  batch boundaries produce identical candidate/V1 observations, and wrong
  scope, workerless, and missing rows never leak.
- **A04 faults**
  (`v2_d08r_a04_candidate_kill_interruption_and_recovery_races`,
  `v2_d08r_a04_candidate_disk_full_rolls_back_and_rejected_checkpoints_hold`):
  isolated child processes are SIGKILLed at candidate hooks
  (`admit-before-commit`, `admit-after-commit`, `telemetry-before-commit`,
  `telemetry-after-commit`, `compact-after-journal`, `compact-after-blocks`,
  `recovery-before-commit`); retry/reopen recovers without missed events,
  duplicated actions, or accepted rejected checkpoints; compact-kill reopens
  also assert `candidate_counts`: `compact-after-journal` retains four hot rows
  with zero blocks/directory rows, while `compact-after-blocks` and
  `recovery-before-commit` publish one directory row, one archived block, and
  zero hot rows, with retry outcome asserted as first archive or no-op.
  Disk-full via `PRAGMA max_page_count` returns `SQLITE_FULL`, leaves logical
  table contents unchanged (row-value table fingerprint; not raw SQLite/WAL/
  schema/file metadata) and cursor unchanged, reopens with integrity intact,
  and retry commits once (`D08R_DISK_FULL_EVIDENCE page_rows=64 hot_count=2049
  cursor=Some("disk-cursor")`).
- **D07 access, mixed, corruption, grant revocation, backup/restore**
  (`v2_d08r_d07_access_candidate_grant_revocation_backup_restore`,
  `v2_d08r_d07_mixed_candidate_backup_restore_table_parity`,
  `v2_d08r_d07_corrupt_candidate_rejects_backup_reads_and_restore`):
  revocation makes authentication, queries using pre-captured owners,
  compaction, and exact replay fail/deny; checkpoint/copy/restore preserves
  revocation, leaves a distinct active grant B able to read its archived/hot
  evidence, and rejects old grant A; mixed hot/archived and restored rows match
  V1 row-for-row; corrupt block frames, directory rows, and hot payloads are
  rejected by integrity, reads, and backup preflight, with corrupt hot payloads
  also rejected by exact replay; missing directory rows and revision-index
  tampering are rejected by integrity and backup preflight (`open_existing`
  alone does not certify integrity); an uncorrupted source still passes
  preflight.
- **Strict pager runtime evidence** (isolated child
  `v2_d08r_strict_pager_child_probe`, parent
  `v2_d08r_strict_pager_runtime_proof_on_candidate`):
  `strict_pager_runtime_bound_status=PASS` (computed by the child from the
  positive baseline/exact-cap/exact-runtime verdicts and both negative
  controls; both child and parent assert the parsed verdicts). Raw marker:
  `baseline_pager=19 baseline_engine_grants=22 attached_grants=19
  attached_lookup_grants=0 detached_grants=3 detached_caches=1
  baseline_work_pager=19 baseline_statements=15 baseline_vm_steps=385
  baseline_callbacks=651 baseline_overshoot=0 baseline_exact_verdict=Pass`.
  DBSTATUS attached pager acquisitions now equal PCache attached page grants
  (`19 = 19`); detached fetches (`3`) are real engine fetches and are not
  counted by attached DBSTATUS. Candidate `query_candidate` installs the
  pager/VM/progress scopes before all candidate SQL (including coverage and
  metadata queries), and the proof isolates setup/snapshot/authentication in
  a separate store, then runs the measured query through a fresh connection
  after resetting the PCache counters. The test-only exact PCache cap
  mechanism closes at `exact_cap=22` (`exact_cap_completed=1 exact_denied=0
  exact_pager=19 exact_work_pager=19 exact_work_statements=15
  exact_work_vm_steps=385 exact_work_callbacks=651 exact_work_overshoot=0
  exact_hard_bound_verdict=Pass exact_runtime_verdict=Pass`) and fails closed
  below it (`under_cap_granted=21 under_cap_denied=1 under_cap_pager=18`,
  `tiny_cap_granted=1 tiny_cap_denied=1 tiny_cap_pager=1`). The fresh unpreamed
  negative control acquires more pager pages and engine grants than baseline
  (`fresh_pager=25 fresh_engine_grants=28`), keeps the same traced completed
  statements (`15`) and VM steps (`385`), matches DBSTATUS pager acquisitions
  to PCache attached grants, and remains `fresh_exact_verdict=Blocked` because
  schema was not prewarmed. Sampled budget `1` fails closed with
  `D11Error::UnsafeResume` when no cursor advances
  (`sampled_outcome=unsafe_resume` with `sampled_pager=2
  sampled_engine_grants=2 sampled_overshoot=1 sampled_hard_verdict=Blocked
  sampled_runtime_verdict=Blocked`), matching D13's non-advancing cursor guard
  rather than returning `Incomplete { before: None }`. The restored guard in
  `query_candidate` returns `UnsafeResume` whenever an incomplete read has no
  observed or last-processed cursor. Empty-owner reads now run through the same
  measured accounting: `v2_d08r_empty_owner_pager_accounting_fails_closed`
  verifies the Complete path reports measured SQL, pager, and progress work
  with zero overshoot, and a budget-1 empty-owner read fails closed instead of
  returning `Complete` with default work. The parent asserts
  `baseline_exact_verdict=Pass`, `exact_hard_bound_verdict=Pass`,
  `exact_runtime_verdict=Pass`, `fresh_exact_verdict=Blocked`, and both sampled
  verdicts as `Blocked`, then recomputes the status from the parsed verdicts.
  The exact cap is a test proof mechanism, not a product threshold; D13
  measured pager ceilings (4096/2048) are not hard runtime bounds, and no
  production enforcement or promotion is claimed.
- **Strict decode-memory qualification evidence** (isolated child
  `v2_d08r_decode_memory_child_probe`, parents
  `v2_d08r_decode_memory_proof_on_candidate`,
  `v2_d08r_decode_memory_approval_controls`,
  `v2_d08r_decode_memory_negative_verdict_blocks_candidate_number`):
  `strict_decode_memory_bound_status=PASS approval=Approved status=Pass
  owner_decision=2026-12-23
  approval_scope=isolated_candidate_bound_decoder_probe
  production_safety=false limits_inclusive=true
  measured_is_approved_ceiling=false`. The test-only approval binds the
  owner-approved inclusive ceilings `max_peak_requested_bytes=1048576`,
  `max_retained_requested_bytes=524288`, `max_stack_scratch_bytes=32768`,
  `max_process_peak_kib=65536`; this is probe qualification scope only, not a
  production safety or hard-bound claim, and the D14 gate's decode-memory
  field remains `BLOCKED`.
  Maximum-valid-frame seed: 128 records in one D10 block, exact
  `uncompressed_bytes=262144`, `max_records=128`,
  `max_uncompressed_bytes=262144`, `max_compressed_bytes=524288`,
  `max_header_bytes=1112`, `frame_limit_bytes=525400`, with deterministic
  high-entropy alphanumeric identity/event padding (`input=incompressible_alnum`);
  the padding fields are high entropy per row, but because D10 metadata,
  locators, and envelopes repeat identity/event strings, the composite block
  still compresses to 67,520 bytes rather than being a worst-case
  incompressible-frame claim. Observed `block_header_bytes=238`, `compressed_bytes=67520`,
  `frame_bytes=67758`, and `decoded_records=128`, `decoded_bytes=262144`,
  `block_reads=1` per maximum read. Repeated decoding ran 16 sequential
  maximum reads in the isolated child; concurrent decoding ran 4 independent
  reader threads with separate candidate connections/authentication and
  per-thread allocation counters, each reading 128 records / 262,144 bytes.
  Captured latest-run allocations (bytes; process memory in KiB):
  `per_decoder_single_peak_requested_bytes=742040`,
  `per_decoder_single_retained_requested_bytes=137442`,
  `bytes_allocated=1939679`, `alloc_calls=9050`, `dealloc_calls=8027`,
  `realloc_calls=15`, `declared_stack_scratch_bytes=16384` (the declared source
  constant `DECOMPRESS_STACK_SCRATCH_BYTES`, not a runtime stack measurement);
  `per_decoder_sequential_peak_requested_bytes=741988`,
  `per_decoder_sequential_retained_requested_bytes=137390`,
  `per_decoder_sequential_alloc_calls=9049`,
  `per_decoder_concurrent_peak_requested_bytes=742024`,
  `per_decoder_concurrent_retained_requested_bytes=137426`,
  `per_decoder_concurrent_alloc_calls=9050`, `concurrent_readers=4`,
  `concurrent_decoded_records=512`, `concurrent_decoded_bytes=1048576`.
  Whole-process scope is reported separately from per-decoder allocations:
  `whole_process_pre_repeat_peak_kib=29720`,
  `whole_process_sequential_peak_kib=29720`,
  `whole_process_concurrent_peak_kib=34424`,
  `measured_process_peak_kib=34424` (process HWM varies by run; observed
  34,228–34,424 KiB across final runs). Combined measured envelope is
  `measured_peak_requested_bytes=742040`,
  `measured_retained_requested_bytes=137442`,
  `measured_process_peak_kib=34424`. The probe PASS bounds only this isolated
  candidate-bound sample and concurrency; it does not prove production safety
  or turn measured numbers into approved ceilings.
  Corruption/oversize controls reject before expensive decode allocation:
  one-over stored header declarations (`record_count=129`,
  `uncompressed_len=262145`, `compressed_len=524289`, `header_len=1113`) all
  fail with `stored compact header bounds` at `bytes_allocated=7417
  peak_delta_bytes=3511 alloc_calls=124` (limit `<131072`); stored frame
  one-over `frame_len=525401` against `limit=525400` fails with `stored frame
  length does not match header` at `bytes_allocated=7456 peak_delta_bytes=3511
  alloc_calls=124`; in-frame corrupt magic and one-over declarations
  (`record_count=129`, `uncompressed_len=262145`, `compressed_len=524289` on
  the 67,758-byte frame) fail with `compact magic`, `record count exceeds the
  128-record cap`, `uncompressed length exceeds the 256 KiB cap`, and
  `compressed length exceeds the codec cap` at `peak_delta_bytes=70696
  alloc_calls=125` (allocated `75130`/`75208`/`75220`/`75208`), each below the
  `329902` pre-decompress bound (`frame_len + 262144`) and therefore rejecting
  before a declared decompression allocation. Approval controls assert the
  exact owner ceilings pass and each one-over value is `Blocked`; explicit
  `Missing` approval yields `Blocked`, and the negative verdict control proves
  a measured candidate number is not accepted as an approved ceiling.
  The production D14 gate and missing safety evidence remain blocked; no
  production safety inference is made from this small probe sample.

### Validation commands and captured counts

Ran in `/tmp/opencode/wt-v2-d08r-safety` on the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture` | PASS | 23 passed, 0 failed, 2 ignored (25 total; 516 filtered). |
| `cargo test --locked -p agenturm-store --lib v2_d08r_ -- --nocapture --test-threads=1` | PASS | 11 passed, 0 failed, 3 ignored (14 total; 527 filtered). |
| `cargo test --locked -p agenturm-store` | PASS | 863 passed, 0 failed, 14 ignored across 22 test binaries and 0 doc-tests (log `/tmp/opencode/d08r-full-store-test.log`). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --locked -p agenturm-store --all-targets -- -D warnings` | PASS | Strict Clippy clean. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS | Strict workspace Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |

The D14 qualification evidence at `/tmp/opencode/d14-out-eb92b056` and its failed
`payload-heavy` run remain preserved; D08R does not replace or promote it.

Follow-up (`agenturm-acy.4.9.2.1`) validation in
`/tmp/opencode/wt-v2-d08r-pager` on the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d08r_ -- --test-threads=1` | PASS | 12 passed, 0 failed, 3 ignored (15 total; 529 filtered). |
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture` | PASS | 23 passed, 0 failed, 2 ignored (25 total; 519 filtered). |
| `cargo test --locked -p agenturm-store` | PASS | 874 passed, 0 failed, 14 ignored across 23 test binaries and 0 doc-tests (log `/tmp/opencode/d08r-pager-full-store-test.log`). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --locked -p agenturm-store --all-targets -- -D warnings` | PASS | Strict Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |

Decode-memory qualification follow-up (`agenturm-acy.4.9.2`, branch
`v2/d08r-decode`, base `f55d7f03f31f839311129a05fca40001daaa7a2b`) validation
on the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d08r_ -- --test-threads=1` | PASS | 12 passed, 0 failed, 3 ignored (15 total; 529 filtered), including the preserved strict pager proof and decode-memory controls. |
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture` | PASS | 23 passed, 0 failed, 2 ignored (25 total; 519 filtered). |
| `cargo test --locked -p agenturm-store` | PASS | 874 passed, 0 failed, 14 ignored across 23 test binaries and 0 doc-tests (log `/tmp/opencode/decode-memory-full-store-tests.log`). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS | Strict workspace Clippy clean. |
| `git diff --check` | PASS | No whitespace errors. |

### Blockers and residual risks

- **Strict pager runtime bound: candidate-bound proof PASS; no production
  enforcement claimed.** The isolated test-only exact PCache proof closes
  runtime SQL accounting (DBSTATUS pager acquisitions 19 = PCache attached
  grants 19) and the exact cap completes at 22 grants and fails closed below
  it. The fresh unpreamed and sampled negative controls remain Blocked as
  expected; the exact cap is a test proof mechanism, not a product threshold.
- **D14 gate decode-memory bound: BLOCKED; isolated D08R qualification
  PASS is test-only.** Owner decision 2026-12-23 supplies inclusive initial
  ceilings for the isolated candidate-bound decoder probe, and that probe
  records `strict_decode_memory_bound_status=PASS` with
  `production_safety=false` and `measured_is_approved_ceiling=false`. This is
  not production decode-memory approval, no production gate/threshold/schema/
  API change was made, and the preserved D14 evidence/gate fields remain
  `decode_memory_bound = BLOCKED`.
- **D08 safety proof: BLOCKED (missing safety evidence remains blocked).**
  Candidate-bound A03/A04/D07 tests and pager/decode probes pass, but the D08
  gate safety evidence path is not satisfied/promoted; no production gate or
  threshold was changed, and D14 `payload-heavy` still fails the 30% size gate
  at 75.28% (unsupported attached telemetry payload bytes remain in
  `d14_payloads`).
- **Candidate revocation/compaction limitation (resolved by 4.9.2.2):**
  previously, under test-only `InlineReplay`, revoking a grant attached to an
  already archived block made later `compact_grant` fail closed with
  `D10 write_compact_blocks: D10 persisted grant changed or is not enabled`
  because existing block discovery authenticated persisted grants. The
  4.9.2.2 rework below removes that cross-owner failure while keeping revoked
  grants denied.

### InlineReplay revocation rework (`agenturm-acy.4.9.2.2`)

**Status: implemented and validated as test-only candidate evidence under the
owner decision recorded 2026-12-23; no promotion, production schema, wiring,
migration, format allocation, or public API change.**

- Ticket: `agenturm-acy.4.9.2.2`; branch/worktree:
  `v2/d08r-revocation` in `/tmp/opencode/wt-v2-revocation`; base
  `f55d7f03f31f839311129a05fca40001daaa7a2b`.
- Owner decision: revocation immediately denies access within the revoked
  scope, including stale handles, cached reads, and restored copies. Mandatory
  exact replay and conflict detection remain without revealing revoked content.
  Unrelated authorized sources continue admission, reading, and compaction
  without decoding revoked blocks. Restored copies never regain revoked
  permissions, and every path fails closed when authorization cannot be
  established.
- Candidate-only change: schema `1402` adds `d14_inline_keys`, keyed by
  `(source_key, event_id, revision)` and carrying the event/record digests,
  owning block and ordinal, observed time, and history sequence. Candidate
  `InlineReplay` writes insert these rows in the same Immediate transaction as
  the compact block. `write_compact_blocks` re-authenticates the grant inside
  that transaction (closing the revocation race) and loads the existing key
  index from `d14_inline_keys` with structural completeness validation instead
  of decoding every existing block. The non-candidate InlineReplay path still
  decodes and therefore still fails closed on a revoked grant; a candidate
  archive without the key index falls back to that fail-closed path.
- Recovery and integrity: `recover_compaction_journals` rebuilds directory rows
  and removes archived hot rows from block header metadata plus the persisted
  inline key index without authenticating or decoding revoked blocks.
  `persist_grant` and `persist_metadata_grant` never re-enable an already
  revoked access domain; re-approval requires a rotated epoch/nonce. Integrity
  checks validate `d14_inline_keys` against decoded block entries using the
  integrity-only `enabled=false` verification path.
- New and updated safety proofs in `archive_lab/v2_d08r_safety.rs`:
  `v2_d08r_d07_access_candidate_grant_revocation_backup_restore` (A revoked
  after archival; stale handles and restored A denied; a fresh same-source,
  same-session active grant on the restored copy sees no revoked A directory
  row or block; B still compacts, reads, replays, accepts post-restore hot
  rows; re-persisting revoked scope denied), `v2_d08r_d07_revoked_grant_conflict_and_cross_source_isolation`
  (unrelated source B compacts after A revocation; same-key different-content
  archival on A is rejected as a conflict without leaking event content;
  persisted A and B access domains are asserted distinct),
  `v2_d08r_d07_concurrent_revocation_compaction_recovery` (SIGKILL at
  `compact-after-journal` and `compact-after-blocks` followed by revocation
  during the pause; recovery completes and B compacts/reads/replays),
  `v2_d08r_d07_concurrent_revocation_before_write_transaction` (test-only
  pause seam immediately before `transaction_with_behavior`; a second
  connection revokes A while the writer is paused, the resumed writer fails
  with `GrantChanged` and commits zero new blocks or journal rows),
  and `v2_d08r_d07_inline_key_index_corruption_fails_closed` (missing key-index
  row fails integrity and compaction as corrupt; absent table falls back to
  fail-closed grant validation).

Validation in `/tmp/opencode/wt-v2-revocation` on the final code head:

| Command | Result | Captured summary |
|---|---|---|
| `cargo test --locked -p agenturm-store --lib v2_d08r_ -- --nocapture --test-threads=1` | PASS | 16 passed, 0 failed, 3 ignored (529 filtered). |
| `cargo test --locked -p agenturm-store --lib v2_d14_ -- --nocapture --test-threads=1` | PASS | 23 passed, 0 failed, 2 ignored. |
| `cargo test --locked -p agenturm-store --lib v2_d10_ -- --nocapture --test-threads=1` | PASS | 10 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p agenturm-store` | PASS | 878 passed, 0 failed, 14 ignored across 24 test binaries and 0 doc-tests (log `/tmp/opencode/revocation-full-store-test.log`). |
| `cargo fmt --all -- --check` | PASS | Formatting clean. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS | Strict workspace Clippy clean (log `/tmp/opencode/revocation-clippy.log`). |
| `git diff --check` | PASS | No whitespace errors. |

### Handoff

Accept the D08R test-only candidate-bound safety evidence, the 4.9.2.1
pager runtime accounting closure, the 4.9.2 owner-approved isolated
decode-memory qualification PASS, and the 4.9.2.2 InlineReplay revocation
rework without promotion or production-safety inference. Keep D14 promotion,
production pager/decode enforcement, and D08 safety evidence BLOCKED; the
payload-heavy size gate and independent hard-bound review remain unresolved.

## Historical decision and handoff (eb92b056)

This decision block belongs to the historical `eb92b056` evidence below; the current exact-main decision is at the top of this report. Historical `format_decision.decision = DO_NOT_PROMOTE`: `size_gate_status = FAIL`,
`safety_proof_status = BLOCKED`, `strict_pager_runtime_bound = BLOCKED`,
`decode_memory_bound = BLOCKED`. The overall D14 gate is **FAIL** because the
payload-heavy workload fails and because measured pager/decode ceilings are not
hard runtime proofs. No format promotion, production wiring, migration, public
API, or permission change is proposed.

Limitations and unresolved risks:

- In this historical snapshot, payload-heavy remained blocked because attached telemetry payload bytes were unsupported/hot. The owner decision and per-source archival support were added later; the current exact-main payload-heavy result and the unchanged non-PASS rule are recorded at the top of this report.
- Supported reclamation temporarily needs roughly the baseline + candidate
  projection on disk (large peak 1.55 GB, writes 1.20 GB); free-space preflight
  rejects unsafe runs but this is a real rollout cost.
- D10 `InlineReplay` exact lookup scans at most 256 owner blocks; this is a
  candidate bound, not a production format guarantee. Large currently has
  8,001 owner blocks across sessions, and the exact replay probe only targets
  its owner's block.
- Candidate 1402 inline key discovery fails closed when `d14_inline_keys` is
  absent or incomplete: absent falls back to legacy full-block decoding, which
  rejects any archive containing a revoked grant. Conflict detection and
  unrelated-owner compaction therefore require an intact candidate key index.
- Pager/D13 ceilings and decode-memory bounds are measured, not hard runtime
  bounds; the isolated D08R candidate-bound exact-pager proof closes runtime
  SQL accounting and the owner-approved isolated decoder probe qualifies test
  probe ceilings, while production runtime enforcement, the D14 gate fields,
  and D08 named safety proofs remain separately blocked.
- Candidate work-summary tables are omitted from the research schema; the V5
  comparison arm retains its historical work-summary separation behavior.
- Reclamation helper is in the test-only `archive_lab` composition; the existing
  production `physical_compaction` path intentionally rejects candidate schema
  version `36` (not supported by production `SCHEMA_VERSION=35`) and was not
  changed.

Historical next step: obtain the format/security owner decision and address hard runtime-bound gaps. Both the payload owner decision and later candidate-bound test proofs are recorded above; the current size redesign is tracked in `agenturm-acy.4.9.3`. No candidate may be promoted while the current D14 size or production hard-bound gates fail or remain blocked.
