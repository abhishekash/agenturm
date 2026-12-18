# C10 SQLite page-size sensitivity (diagnostic)

## Result

The fresh 1, 2, and 4 KiB pairs show a page-size tradeoff, not a qualification:
smaller pages reduced absolute allocated bytes for both engines, but compact's
allocated savings relative to same-size V1 also declined. WAL frame counts rose
substantially as pages got smaller. None of the sizes reached the 50% allocated
storage gate.

All runs are diagnostic-only, including the 4 KiB control. The page-size value
was explicitly selected for this sweep; this does not change the default or
qualify a production layout.

## Matched full-fixture measurements

Each row is a fresh canonical C10 run from base `0a1d00663ed370430625c98b5f147ae34717e0fa`.
For every profile/size pair, V1 and compact were both configured to the same
page size before schema initialization, and their actual `PRAGMA page_size`
values were asserted equal before fixture admission. Runs used the unchanged
A01 producer, seed `35035`, two sources, 20,000 observations per profile, the
same producer batch/commit order, and compact `producer-batch` admission order
(the default; session-index locality was not used), WAL/FULL, autocheckpoint
disabled, and neutral initial retention with no retention actions. The original
page-size reports predate the #620 order selector; their machine-readable
profiles now explicitly carry `candidate_admission_order: producer-batch`,
annotated from the exact runner path without changing any measured values.
Allocated bytes cover sealed DB + WAL + SHM. WAL frames are computed as
`(WAL logical bytes - 32) / (page size + 24)`.

| Profile | Page size | V1 allocated bytes | Compact allocated bytes | V1 WAL frames | Compact WAL frames | Compact savings vs V1 |
|---|---:|---:|---:|---:|---:|---:|
| Standard | 1 KiB | 46,792,704 | 32,641,024 | 44,227 | 30,886 | 30.24% |
| Standard | 2 KiB | 53,776,384 | 35,872,768 | 25,777 | 17,230 | 33.29% |
| Standard | 4 KiB | 65,560,576 | 41,390,080 | 15,822 | 10,020 | 36.86% |
| Tool-heavy | 1 KiB | 39,944,192 | 29,343,744 | 37,723 | 27,771 | 26.53% |
| Tool-heavy | 2 KiB | 49,405,952 | 32,489,472 | 23,683 | 15,613 | 34.23% |
| Tool-heavy | 4 KiB | 61,136,896 | 37,994,496 | 14,748 | 9,196 | 37.85% |

Relative to 4 KiB, compact allocated storage was lower at 2 KiB by 5,517,312
bytes (13.33%) for Standard and 5,505,024 bytes (14.49%) for Tool-heavy. At 1
KiB it was lower by 8,749,056 bytes (21.14%) and 8,650,752 bytes (22.77%),
respectively. This absolute reduction comes with more WAL frames and a smaller
compact-vs-V1 savings percentage; the storage gate remains unmet in every pair.

## Read parity and remaining blockers

- **C07 history:** all 20,000 rows matched V1 page-for-page over 10 pages at
  each page size. C07 logical hashes were identical across 1/2/4 KiB.
- **C08 roster:** all 200 sessions matched V1, with no extra page or partial
  lifecycle coverage. C08 logical hashes were identical across sizes.
- **C09 usage:** outcomes were identical across sizes. Standard matched V1 but
  was incomplete because both engines were scan-limited. Tool-heavy matched
  V1 and completed at all three sizes.
- Producer records, batches, expected projections, row counts, WAL/FULL,
  autocheckpoint, and retention state matched the canonical contracts.
- Every run is explicitly marked diagnostic-only. None meets the 50% allocated
  storage gate; Standard also retains its C09 scan-limit blocker.
- No latency or throughput measurements were collected.

The same ignored C10 test endpoint, producer, producer-batch admission order,
C07/C08/C09 read paths, and checkpoint measurement point were used. The only
database-layout control is a test-only page-size setting applied before
schema/WAL initialization to the fresh V1 and compact databases, with a
pre-admission equality assertion. No user database was opened.

## Reproduction and retained evidence

Use a distinct new output directory outside HOME for each invocation:

```sh
AGENTURM_C10_PAGE_SIZE_BYTES=2048 \
AGENTURM_C10_ADMISSION_ORDER=producer-batch \
AGENTURM_C10_OUTPUT_DIR=/absolute/new/page-size-2048 \
  cargo test -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_PAGE_SIZE_BYTES=1024 \
AGENTURM_C10_ADMISSION_ORDER=producer-batch \
AGENTURM_C10_OUTPUT_DIR=/absolute/new/page-size-1024 \
  cargo test -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_PAGE_SIZE_BYTES=4096 \
AGENTURM_C10_ADMISSION_ORDER=producer-batch \
AGENTURM_C10_OUTPUT_DIR=/absolute/new/page-size-4096 \
  cargo test -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture
```

The complete machine-readable reports, including actual page sizes, WAL frame
counts, explicit candidate admission order, file hashes, inventories, read
checks, and blockers, are retained as
[1 KiB JSON](evidence/2026-12-18-c10-page-size-1024.json),
[2 KiB JSON](evidence/2026-12-18-c10-page-size-2048.json), and
[4 KiB JSON](evidence/2026-12-18-c10-page-size-4096.json).
