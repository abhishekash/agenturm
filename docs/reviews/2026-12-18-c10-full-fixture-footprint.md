# C10 full-fixture footprint diagnosis

**Result: measured footprint blocker; neither profile qualifies.** This report
attributes the retained synthetic run's allocated DB/WAL/SHM bytes without
changing the gate's measurement point. The sealed qualification remains
`measurement_only_not_qualified`.

## Decision summary

| Profile | V1 allocated | Compact allocated | Gate reduction | 50% maximum compact size | Compact exceeds maximum by |
|---|---:|---:|---:|---:|---:|
| standard | 65,560,576 B | 41,390,080 B | 36.86% (3,686 bp) | 32,780,288 B | **8,609,792 B** |
| tool-heavy | 61,136,896 B | 37,994,496 B | 37.85% (3,785 bp) | 30,568,448 B | **7,426,048 B** |

The exact reductions from the allocated-byte totals are 36.8674% and
37.8534%; the gate records integer basis points by truncation. Compact would
need another 20.80% of its current standard allocation and 19.55% of its
current tool-heavy allocation removed to reach the existing limit.

The retained gate totals are the authoritative C10 footprint result. They
count the sealed `history.sqlite`, `history.sqlite-wal`, and
`history.sqlite-shm` files with automatic checkpointing disabled during the
producer run. `dbstat` page bytes below describe the current committed
main-plus-WAL database image; they are diagnostic attribution, **not additional
bytes to add to the gate total**.

## Gate-measured file breakdown

These are the filesystem-allocated bytes recorded in the sealed report. All
three files are included; the component sums reconcile exactly to the gate
totals.

| Profile | Engine | `history.sqlite` | `history.sqlite-wal` | `history.sqlite-shm` | Total |
|---|---|---:|---:|---:|---:|
| standard | V1 | 237,568 B | 65,191,936 B | 131,072 B | 65,560,576 B |
| standard | compact | 4,096 B | 41,287,680 B | 98,304 B | 41,390,080 B |
| tool-heavy | V1 | 237,568 B | 60,768,256 B | 131,072 B | 61,136,896 B |
| tool-heavy | compact | 4,096 B | 37,892,096 B | 98,304 B | 37,994,496 B |

WAL alone is 99.40–99.75% of each allocated total. The smaller compact
main-file and SHM allocations help, but the remaining gap is dominated by
retained WAL frames.

## Committed database pages (`dbstat`)

Read-only inspection of fresh copies showed 4,096-byte pages and no freelist
pages. These bytes count each page in the current committed database image once,
regardless of how often that page was written to the WAL.

| Profile | Engine | Committed pages | Committed page bytes | Largest b-tree page counts (pages; bytes) |
|---|---|---:|---:|---|
| standard | V1 | 3,739 | 15,314,944 B | observations 1,824; 7,471,104 B · by-session 305; 1,249,280 B · by-source-time 579; 2,371,584 B · by-time 339; 1,388,544 B · usage-by-time 339; 1,388,544 B · observation PK 283; 1,159,168 B |
| standard | compact | 2,692 | 11,026,432 B | observations 1,120; 4,587,520 B · by-session 238; 974,848 B · by-source-time 414; 1,695,744 B · by-time 249; 1,019,904 B · usage-by-source-time 414; 1,695,744 B · observation PK 189; 774,144 B |
| tool-heavy | V1 | 3,139 | 12,857,344 B | observations 1,544; 6,324,224 B · by-session 308; 1,261,568 B · by-source-time 579; 2,371,584 B · by-time 354; 1,449,984 B · observation PK 283; 1,159,168 B |
| tool-heavy | compact | 2,082 | 8,527,872 B | observations 934; 3,825,664 B · by-session 238; 974,848 B · by-source-time 414; 1,695,744 B · by-time 238; 974,848 B · observation PK 189; 774,144 B |

The committed image is smaller by **4,288,512 B (1,047 pages, 28.00%)** for
standard and **4,329,472 B (1,057 pages, 33.67%)** for tool-heavy. The
observation table is the largest committed object in every layout. The
by-source-time index is the largest committed secondary index. The by-session
index contributes the most WAL frames and supports session-ordered readers.

## WAL frame volume and write amplification

The retained WALs use 4,096-byte pages plus 24 bytes of frame header (4,120 B
per frame) and a 32-byte WAL header. All frame headers matched the WAL salts
through the end of each file, and there were no frames after the final commit.
Repeated frames are page-image writes, not extra committed database pages.

| Profile | Engine | Committed WAL frames | WAL commits | Distinct page numbers in WAL | Repeated writes | Frames / distinct page | WAL logical bytes |
|---|---|---:|---:|---:|---:|---:|---:|
| standard | V1 | 15,822 | 80 | 3,698 | 12,124 | 4.28× | 65,186,672 B |
| standard | compact | 10,020 | 90 | 2,692 | 7,328 | 3.72× | 41,282,432 B |
| tool-heavy | V1 | 14,748 | 82 | 3,097 | 11,651 | 4.76× | 60,761,792 B |
| tool-heavy | compact | 9,196 | 92 | 2,082 | 7,114 | 4.42× | 37,887,552 B |

The batch counts in the sealed report (80 standard, 82 tool-heavy) are not
assumed to equal WAL commit counts. Compact had 10 additional WAL commit
boundaries than the input-batch count in both profiles: 90 vs 80 for standard
and 92 vs 82 for tool-heavy.

### Largest WAL b-tree contributors

For this attribution, each commit was reconstructed in an isolated scratch
copy. Frames in that transaction were assigned to the b-tree owning their page
at the transaction's commit boundary, as read with `dbstat`. All frames mapped
to a b-tree at that boundary. The result is a page-write attribution, not an
SSD/device-write measurement.

| Profile | B-tree | V1 frames (frame bytes) | Compact frames (frame bytes) | V1 share of WAL frames | Compact share |
|---|---|---:|---:|---:|---:|
| standard | `agenturm_observations_by_session` | 9,088 (37,442,560 B) | 4,755 (19,590,600 B) | 57.44% | 47.46% |
| standard | `agenturm_observations` | 2,004 (8,256,480 B) | 1,284 (5,290,080 B) | 12.67% | 12.81% |
| standard | `agenturm_observations_by_source_time` | 1,053 (4,338,360 B) | 802 (3,304,240 B) | 6.66% | 8.00% |
| tool-heavy | `agenturm_observations_by_session` | 9,265 (38,171,800 B) | 4,891 (20,150,920 B) | 62.82% | 53.19% |
| tool-heavy | `agenturm_observations` | 1,730 (7,127,600 B) | 1,097 (4,519,640 B) | 11.73% | 11.93% |
| tool-heavy | `agenturm_observations_by_source_time` | 1,058 (4,358,960 B) | 810 (3,337,200 B) | 7.17% | 8.81% |

The by-session index is only 974,848–1,261,568 B in the committed image, yet
accounts for 18.68–36.40 MiB of WAL frame bytes: about 20.1–30.3 frame-bytes
per committed index byte. At transaction boundaries, individual pages in that
index were rewritten as many as 49–75 times. The source fixture cycles through
200 sessions while admitting batches of up to 256 rows, consistent with the
observed repeated index-page updates; this diagnosis did not test a reordered
admission strategy.

The four-page `agenturm_session_summaries_by_activity` tree is another small
but repeatedly updated structure: 279–288 frames, or about 1.10–1.13 MB of
frame bytes across these runs. This is secondary to the by-session index.

## Separate checkpoint diagnostic — not the gate result

I checkpointed fresh, separate copies using `PRAGMA wal_checkpoint(TRUNCATE)`
with `synchronous=FULL` and `wal_autocheckpoint=0`. Both engines received the
same explicit checkpoint operation. The checkpoint returned `(0, 0, 0)` in
each case; the WAL was zero bytes while the DB connection remained open.

Before and after checkpoint, per-table row counts and SHA-256 digests matched
for every table (20 V1 tables and 18 compact tables), `dbstat` page inventories
matched, `PRAGMA integrity_check` returned `ok`, and `foreign_key_check`
reported no violations. This establishes that this diagnostic checkpoint
preserved the copied stores' table contents; it does not change the sealed
measurements.

| Profile | V1 checkpointed allocated (logical) | Compact checkpointed allocated (logical) | Allocated diagnostic reduction | Compact over half of V1 allocated |
|---|---:|---:|---:|---:|
| standard | 15,450,112 B (15,446,016 B) | 11,128,832 B (11,124,736 B) | 27.97% | **3,403,776 B** |
| tool-heavy | 12,992,512 B (12,988,416 B) | 8,626,176 B (8,626,176 B) | 33.61% | **2,129,920 B** |

Allocated diagnostic totals are filesystem allocation on the scratch filesystem;
logical totals are the exact file lengths. Both comparisons miss 50%.

Checkpointing the compact copy alone removes 30,260,096 logical bytes for
standard and 29,363,776 B for tool-heavy from its sealed logical total. But
checkpointing V1 under the same conditions also shrinks its comparison total.
Even these matched diagnostic totals miss the 50% line. They are **not a
replacement** for the measured gate totals above.

## Finding and next qualification step

Checkpoint/truncate is a measured, content-preserving SQLite operation on
these copies, but it does not reach the 50% target under matched comparison
conditions. The evidence therefore supports a **measured blocker**, not a
claim that a specific schema or admission optimization is qualified.

Removing or weakening the by-session index is not a safe footprint-only change:
the existing C07/session-history and session-reader paths use that ordering,
and C10 already records incomplete or differing C09 outcomes. Any change to
index composition, row layout, or transaction scheduling needs the exact
projection and C07/C08/C09 parity checks, plus the same untouched C10 storage
gate. No such candidate was measured here.

The retained full-fixture report also has independent C09 blockers: standard
is scan-limited in both engines; tool-heavy has differing bounded usage
results and differing scan-limit status. This footprint diagnosis does not
resolve those blockers or qualify the store.

## Method and scope

- Source: canonical synthetic full-fixture run, seed `35035`, 20,000 producer
  rows per profile, 80/82 input batches, WAL/FULL, no retention actions.
- All live inspection, commit-boundary attribution, and checkpoint work used
  separate scratch copies below `/tmp/opencode`; the retained fixture was only
  listed, hashed, and copied. Its hashes were rechecked after analysis.
- Read-only `dbstat` and WAL parsing used Python SQLite 3.45.1, Linux, and
  4,096-byte pages. Checkpoint diagnostics used separate copies with matched
  `synchronous=FULL`, auto-checkpoint disabled, and an explicit truncate
  checkpoint.
- WAL object ownership is measured at commit boundaries. A page reused by
  another b-tree within a transaction can be assigned to its owner at that
  commit; SQLite does not store a historical table/index label in each WAL
  frame. The total frame counts and file bytes do not depend on this
  attribution.
- This fixture is synthetic and narrow: it does not exercise production
  runtime collection, payload/OTLP workloads, retention pruning, migration,
  large telemetry, or long-ID workloads. WAL frame bytes are not a claim about
  physical device writes.

## Retained source identity

The fixture root is
[`/tmp/opencode/agenturm-c10-full-fixtures-20261218-final`](file:///tmp/opencode/agenturm-c10-full-fixtures-20261218-final).
The sealed machine report is
[`report.json`](file:///tmp/opencode/agenturm-c10-full-fixtures-20261218-final/report.json),
SHA-256:
`8a2474c5a7fc395f1faa4f0283ae00de1255ea6055d185f14991f5cc69106f78`.

The sorted file-manifest digest is
`ce4f111ea251abe5367ad2ef3e45f58ec8ce84df94601530e99d9aac1acf5252`.
It is SHA-256 over each sorted relative path, a NUL byte, the file's lowercase
SHA-256, then a newline. Individual DB/sidecar hashes:

| Profile | Engine | `history.sqlite` SHA-256 | `history.sqlite-wal` SHA-256 | `history.sqlite-shm` SHA-256 |
|---|---|---|---|---|
| standard | V1 | `ba5333a3c35c3c122367677ab3ae8d1bce52bbb0f1aaadeaa93eb73b19432ed5` | `0644a0882751fcca342c7a6431affb459a41dd1f28da0daaabd3a729c18b294e` | `cee6ef6f61e42a82acda5c735ba654ce3922f7e9a9b36b067946981babb79683` |
| standard | compact | `edbee11a2e909b4413b8e2265b665c0f156aaba120e5c715a11d8fc30ba789d7` | `91c62ab644acc4a0d23608f810c161dac660cefcc9a070bead194e1f57fb5fc3` | `2f9fcfbaec04c2c8f1e4051c5e2099b85e4b4ea5d8f1b5bea3a827b7d85f638b` |
| tool-heavy | V1 | `c6cd1df8ccf7719e99ad38f6ed68ab83ef125e8c014ec9cafe18344616ea0c48` | `9890ff68da2dbbd0d9a31af1c88a8ee44c566dba2d13bfce59e7d11bedbb523a` | `f9ebc88d816559ad2b85625cf9cc3efae3d8e720250cd49eb9ee1050518a4e9b` |
| tool-heavy | compact | `edbee11a2e909b4413b8e2265b665c0f156aaba120e5c715a11d8fc30ba789d7` | `53249ee47f75195ac93f75dee71b8ae3c5914394b29a3abbef8a07babfeb71d4` | `e6df1a39c1d388d89b406e381cb0cc6e70e4e3c816dc3e728adaa2cf0cb4da61` |

The source `qualification-summary.md` and `.html` hashes are covered by the
manifest. This report is an analysis of those retained synthetic artifacts,
not a replacement qualification bundle.
