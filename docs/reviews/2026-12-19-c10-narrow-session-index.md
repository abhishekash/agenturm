# C10 narrower session-index experiment

**Disposition: reject this layout for qualification.** Replacing the compact session index `(session_key, observed_at_unix_ns, event_id, revision)` with `(session_key, observed_at_unix_ns)` cleared the footprint threshold on both full fixtures. It removed the ordered access path within a timestamp group, so the existing reader can sort or examine a large group before returning a small page. The default candidate layout is unchanged.

## Measured footprint

Both experiments used the full 20,000-row A01 fixtures, seed `35035`, producer batch order, 4 KiB pages, WAL/FULL, autocheckpoint disabled, and zero retention actions. Allocated bytes include the sealed SQLite database, WAL, and SHM. The control used the existing compact index; the diagnostic used the narrower index.

| Profile | V1 allocated | Compact control | Narrow compact | Narrow savings vs V1 | Below 50% ceiling by |
|---|---:|---:|---:|---:|---:|
| Standard | 65,560,576 B | 41,390,080 B | 30,404,608 B | 53.62% | 2,375,680 B |
| Tool-heavy | 61,136,896 B | 37,994,496 B | 26,697,728 B | 56.33% | 3,870,720 B |

| Profile | Total compact WAL frames, control → narrow | Session-index WAL frames, control → narrow |
|---|---:|---:|
| Standard | 10,020 → 7,361 | 4,755 → 2,089 |
| Tool-heavy | 9,196 → 6,462 | 4,891 → 2,150 |

The session index dropped from 974,848 to 405,504 committed bytes on both profiles. WAL attribution maps each committed transaction’s frames to b-tree ownership at that boundary, using scratch copies; it is not a measurement of physical device writes.

## Read behavior

- Both layouts matched all 20,000 C07 history rows and 200 C08 roster sessions per fixture. C09 matched between layouts and against V1: tool-heavy completed; standard reported partial coverage on both engines.
- The dedicated C07 diagnostic compares the original and narrower paths on 4,096 rows tied at one timestamp, with revision cursors, and on a pinned snapshot after a correction and 4,097 rows tied at a later timestamp. It checks exact results separately from SQLite VM work. Returning two rows after fetching three selection rows does not constrain the work inside SQLite.
- Measured VM steps rose from **423 to 123,283** for the tie page and from **29,074 to 106,885** for the pinned page. Both queries returned the same rows as the original index. This rules out simply substituting the narrower index with the current reader.
- Do not impose a new tie cap, silently omit rows from a pinned page, or change checkpoint conditions to claim qualification. A follow-up design needs an ordered seek within large timestamp groups and must be remeasured against both fixtures. This experiment provides no latency, production-dispatch, or C10 qualification evidence.

## Reproduction

Use fresh synthetic output roots. The controls differ only in the candidate session index; the experimental setting is available only in the test runner.

```sh
AGENTURM_C10_OUTPUT_DIR=/absolute/new/control \
  AGENTURM_C10_SESSION_INDEX_PATH=full-order \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

AGENTURM_C10_OUTPUT_DIR=/absolute/new/narrow \
  AGENTURM_C10_SESSION_INDEX_PATH=narrow-time-only \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture

python3 scripts/storage_v2_c10_narrow_index_attribution.py /absolute/new/control /absolute/new/narrow
cargo test --locked -p agenturm-store --lib v2_c07_narrow_session_index_ties_and_pinned_newer_rows -- --nocapture
```

Retained synthetic reports: `/tmp/opencode/agenturm-c10-narrow-verified.atzUd9/control/report.json`, `/tmp/opencode/agenturm-c10-narrow-verified.atzUd9/narrow/report.json`, and `/tmp/opencode/agenturm-c10-narrow-verified.atzUd9/attribution.json`. File hashes, lengths, and allocated bytes were verified after attribution.
