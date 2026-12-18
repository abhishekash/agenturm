# C10 session-index locality experiment

## Result

Sorting compact-candidate observation inserts by the existing session-history
index key reduced the sealed candidate footprint in both fresh full-fixture
runs. This is a preliminary one-run-per-variant storage result, not a
qualification: the C10 50% allocated-storage target remains unmet, and the
existing C09 blockers remain.

The test-only candidate variant pre-interns session keys in producer order,
then writes retained observations within each unchanged batch transaction in
`(session_key, observed_at_unix_ns, event_id, revision)` order. That is the
existing `agenturm_observations_by_session` key. The producer, batch contents,
batch/commit order, schema, index, readers, and measurement endpoint were not
changed. Production admission has no locality-mode entry point.

## Measurements

Each cell is a fresh canonical run against a fresh V1 store and a fresh compact
candidate. Both variants used the same deterministic A01 source (`seed=35035`,
two sources, 20,000 observations per profile), WAL/FULL, autocheckpoint disabled,
4 KiB pages, and the neutral initial retention state. No retention ran.
`allocated` is the sealed DB + WAL + SHM filesystem allocation. WAL frames are
derived from the raw WAL length as `(logical_bytes - 32) / (page_size + 24)`.

| Profile | Compact order | Allocated bytes | WAL frames | Candidate pages |
|---|---|---:|---:|---:|
| Standard | Producer batch (control) | 41,390,080 | 10,020 | 2,692 |
| Standard | Session-index locality | 40,427,520 | 9,786 | 2,551 |
| Tool-heavy | Producer batch (control) | 37,994,496 | 9,196 | 2,082 |
| Tool-heavy | Session-index locality | 37,384,192 | 9,047 | 2,044 |

| Profile | Allocated reduction vs control | WAL logical-byte reduction | Target progress vs V1 |
|---|---:|---:|---:|
| Standard | 962,560 bytes (2.33%) | 964,080 bytes (234 frames) | 36.86% → 38.33% |
| Tool-heavy | 610,304 bytes (1.61%) | 613,880 bytes (149 frames) | 37.85% → 38.85% |

The 50% allocated-reduction gate is still short by 7,647,232 bytes for Standard
and 6,815,744 bytes for Tool-heavy. No admission latency or throughput benchmark
was collected.

## Read and qualification checks

- **C07 history:** all 20,000 rows matched V1 page-for-page over 10 pages in
  each profile. Control and locality runs had identical C07 logical hashes.
  The existing cursor derivation and query loop were unchanged.
- **C08 roster:** all 200 sessions matched V1, with no additional page and no
  partial lifecycle coverage. Control and locality runs had identical roster
  hashes.
- **C09 usage:** unchanged between control and locality. Standard matched
  results but remained incomplete because both engines were scan-limited.
  Tool-heavy remained incomplete: V1 and compact results differed, and compact
  was scan-limited while V1 was not.
- Both candidate modes retained the expected 20,000 observations, batch
  receipts, source rows, session summaries, and neutral retention state.
- Neither profile qualified: the 50% storage gate and the C09 completeness
  requirements remain unmet.

## Reproduction and evidence

Run the unchanged ignored C10 endpoint twice with distinct new output
directories. Omit the admission-order variable for the control; set it to
`session-index-locality` for the experiment:

```sh
AGENTURM_C10_OUTPUT_DIR=/absolute/new/control \
  cargo test -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_ADMISSION_ORDER=session-index-locality \
AGENTURM_C10_OUTPUT_DIR=/absolute/new/experiment \
  cargo test -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture
```

The complete machine-readable reports, including file hashes, inventories,
read checks, and blockers, are retained as
[control JSON](evidence/2026-12-18-c10-session-locality-control.json) and
[experiment JSON](evidence/2026-12-18-c10-session-locality-experiment.json).
