# C10 test-only hybrid session-index diagnostic

## Result

The test-only hybrid session index matched the C07 history contract and
surpassed the **actual 50% allocated DB/WAL/SHM reduction threshold** in both
canonical 20,000-observation profiles. It is still a diagnostic, not a
qualification: this index is test-only, the Standard profile's C09 usage read
remains incomplete because both V1 and compact are scan-limited, and the dense
tie VM-step count is higher than the full-order baseline. No production path,
latency claim, or release conclusion follows from this experiment.

The comparison used fresh runs from the same commit and deterministic A01
fixture. The full-order run is the compact wide-index baseline; the
hybrid-promoted run replaces that index only in the C10 test fixture. Both
profiles use seed `35035`, two sources, 200 sessions, 20,000 observations,
4 KiB pages, WAL/FULL, disabled autocheckpoint, and no retention.

## Full-fixture storage comparison

Allocated bytes are the sealed `history.sqlite` + WAL + SHM (and any journal)
filesystem allocation. The target ceiling is exactly half of each V1
allocation; positive headroom means the candidate is below that ceiling. This
is the C10 50% gate itself, not a second headroom preference.

| Profile | V1 allocated | Full-order allocated | Full-order reduction | Hybrid allocated | Hybrid reduction | 50% ceiling | Full-order gap | Hybrid headroom |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Standard | 65,560,576 B | 41,390,080 B | 36.86% | 30,457,856 B | 53.54% | 32,780,288 B | 8,609,792 B | 2,322,432 B |
| Tool-heavy | 61,136,896 B | 37,994,496 B | 37.85% | 26,767,360 B | 56.21% | 30,568,448 B | 7,426,048 B | 3,801,088 B |

| Profile | V1 WAL frames | Full-order WAL frames | Hybrid WAL frames |
|---|---:|---:|---:|
| Standard | 15,822 | 10,020 | 7,374 |
| Tool-heavy | 14,748 | 9,196 | 6,479 |

The hybrid met the storage gate in these runs; the full-order baseline did not.
The hybrid remained explicitly diagnostic-only in the machine-readable report.
The Standard profile remains blocked from a complete C10 result by the
pre-existing C09 scan limit on both engines. Tool-heavy C09 completed and
matched, but its test-only hybrid path is not a production qualification.

## Session-index overhead and boundedness

SQLite `dbstat` reports the following committed page bytes for the session
index and hybrid sidecar:

| Component | Full-order baseline | Hybrid |
|---|---:|---:|
| Session/time index | 974,848 B | 405,504 B |
| Promoted dense-order index | — | 4,096 B |
| Dense-group table | — | 4,096 B |
| Session index plus sidecar | 974,848 B | 413,696 B |
| Net index/sidecar reduction | — | 561,152 B |

No canonical fixture group reached the 32-row promotion threshold, so the
hybrid's 8,192 B sidecar footprint here is its measured base allocation, not a
constant bound for arbitrary data. Variable storage grows with promoted data:
the group directory is proportional to the number of promoted
`(session, timestamp)` groups, and the dense-order index and promotion flags
are proportional to the number of observations in those groups. The
per-observation test promotion flag also increased the observation table by
53,248 B (Standard) and 57,344 B (Tool-heavy). Across all indexes, `dbstat`
bytes fell by 565,248 B in each
profile; total `dbstat` bytes fell by 503,808 B and 499,712 B, respectively.
The substantially larger sealed DB/WAL/SHM differences above are the measured
full-fixture totals; this report does not attribute all of that difference to
index pages alone.

The hybrid query seeks timestamp groups through the narrow index and consults
the dense-group summary to skip groups wholly newer than a pinned watermark.
Sparse groups are limited to fewer than 32 rows; promoted groups use the
ordered dense index and stop at the page selection limit. The adversarial
promotion fixture verifies the 31-to-32 crossing and transactional rollback
and replay behavior. These bounds describe selection work, not fixed storage
overhead.

## C07 VM work and correctness

SQLite VM steps were counted with a progress handler on every VM instruction.
The same compact fixture was measured first with the full-order index and then
with the hybrid path; both returned the same page as V1.

| Read | Full-order VM steps | Hybrid VM steps | Difference |
|---|---:|---:|---:|
| 4,096 equal-time ties | 423 | 530 | +107 (+25.3%) |
| Pinned read with 4,097 later rows | 29,074 | 492 | −28,582 (98.3% fewer; 59.1× lower) |

Both selection paths fetched three rows for a two-row page (including the
`has_more` lookahead). The hybrid skipped the all-newer group and returned no
sparse rows in these dense adversarial cases. The tie query's small absolute
VM-step regression is retained as a result, not hidden by the pinned-read
improvement. No latency or throughput benchmark was collected.

Additional synthetic checks passed:

- The 31-row sparse group remained unpromoted. An injected failure while
  admitting row 32 left the observation, group directory, and promotion flags
  unchanged. Retrying committed exactly 32 promoted rows; replay returned the
  original sequence without duplicating observations or group counts.
- V1 and hybrid pages matched for equal-time ties, a revision cursor, and the
  original pinned snapshot after later rows and a correction were admitted.
- Global source ties and authorization matched for both allowed sources, one
  allowed source, and a denied source.
- On each canonical fixture, global and session-scoped C07 reads matched all
  20,000 rows, and C08 matched all 200 sessions. C09 matched on both profiles;
  Standard was incomplete because both implementations were scan-limited,
  while Tool-heavy completed.

## Implementation boundary

The hybrid schema setup, promotion trigger, reader dispatch, VM counters, and
adversarial tests are guarded by `cfg(test)`. The narrow-only index setup and
diagnostic are also test-only. The default candidate layout and production
admission/read dispatch are unchanged. The C10 runner independently selects
`full-order` (the default when the variable is unset), `narrow-time-only`, or
`hybrid-promoted` using `AGENTURM_C10_SESSION_INDEX_PATH`.

## Reproduction and evidence

Run each command with a new, empty absolute output directory:

```sh
AGENTURM_C10_OUTPUT_DIR=/absolute/new/full-order \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_OUTPUT_DIR=/absolute/new/narrow \
AGENTURM_C10_SESSION_INDEX_PATH=narrow-time-only \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_OUTPUT_DIR=/absolute/new/hybrid \
AGENTURM_C10_SESSION_INDEX_PATH=hybrid-promoted \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture
```

Machine-readable reports, including file hashes, inventories, read checks,
actual threshold headroom, and blockers:

- [Full-order baseline JSON](evidence/2026-12-19-c10-hybrid-full-order.json)
- [Hybrid-promoted JSON](evidence/2026-12-19-c10-hybrid-promoted.json)

The measurements were produced at task commit
`01c6f4b044ad0fd7dbb0843501d702818507ea65`, based on
`6e3d79e5cae241285a07b561c4bfd355908769ad`. They are pre-merge evidence.
During PR preparation, this branch was normally merged with #622 commit
`a66b520e6cf5942386a812f29eaab21454c4bf09`, producing merge commit
`13ee398cf4ca1e6ffb331a5e9b164eb814ece4d5`. The retained measurements were not
rerun on that merged tree and make no qualification claim.

The merged tree's unset-variable default was verified separately from merge
commit `13ee398cf4ca1e6ffb331a5e9b164eb814ece4d5`: the C10 runner selected
`full-order`, and session-scoped C07 matched all 20,000 rows in both profiles.
Both remained measurement-only/not qualified. This check does not refresh the
hybrid storage comparison or qualify either diagnostic. See the
[post-merge default-run JSON](evidence/2026-12-19-c10-merge-full-order-default.json).
