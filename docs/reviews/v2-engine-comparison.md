# Storage V2 engine and compression comparison (A05)

17 December 2026 · Linux x86_64 · base `5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f` · A05 benchmark-only study · Synthetic fixtures only

**Recommendation:** keep `sqlite-current` as the production observation-history baseline and make no production storage, schema, dependency, or host-wiring change from this study. `sqlite-compact` and `sqlite-zstd-blocks` reached full synthetic parity but are benchmark-only prototypes and remain exploratory. `duckdb-parquet` is a non-equivalent historical-analysis prototype (transactional concurrent-writer parity withheld). `redb` and Dolt have no measured results in this environment and are reported as unsupported/null, never zero. A06 should decide whether to sponsor production prototypes from these exploratory results.

[Self-contained HTML](v2-engine-comparison.html) · Script: `scripts/storage_v2_compare.py` · Script SHA-256: `514d2a9191c9d998286e6b47a3bdfd25fa0908fb56ea1b587fd6176eb71cb5d1`

## Scope and method

- **Workload:** deterministic synthetic adapter-protocol fixture `standard-smoke`, seed `35035`: 2 sources, 4 scoped sessions, 520 retained observations, 10 ingest batches. No operator database, provider file, network, or private content is read. The script builds the same fixture in memory once, then every engine loads and verifies the same fixture manifest and digest.
- **Digests:** each engine must match the same logical-row digest and page-order digest. Different fixture digests are rejected before a layout directory is created.
- **Fresh processes:** each measured operation runs in a new child Python process and the parent records wall-clock milliseconds including interpreter startup: ingest, random lookup (32 deterministic sampled keys), page order, concurrent reader (reader child while a writer child holds an uncommitted delta and then commits), online backup plus fresh restore-read verification, and maintenance (SQLite `wal_checkpoint(TRUNCATE)` + `optimize` + `ANALYZE` + `VACUUM` + `integrity_check`; DuckDB/Parquet exploratory rewrite) plus fresh post-maintenance verification.
- **Exact-once byte accounting:** the final layout directory is walked recursively; every regular file is counted once by raw bytes and role (`main`, `wal`, `shm`, `journal`, `sidecar`, `replay`, `locator`, `blocks`, `index`, `other`). Symlink and hard-link aliases are rejected. SQLite `dbstat` page attribution is reported only as a subset of the already-counted main file, never added to raw allocation. SQLite read-only verification leaves a 32,768-byte `-shm` sidecar and a 0-byte `-wal` file in the snapshot; both are counted once.
- **Parity gates:** logical digest match, random lookup, page order, replay idempotency/conflict rejection, concurrent reader, backup/restore, and maintenance preservation. An unavailable engine or missing measurement is `null` with a reason, never zero. A non-equivalent or exploratory prototype is excluded from production recommendation.
- **Limits of the numbers:** one bounded run per operation, on one Linux x86_64 host, including Python process startup. These are raw single-run exploratory samples, not statistical distributions or production SLAs. A second run with the same fixture produced identical layout bytes and file hashes for SQLite layouts but materially different ingest timings (for example compact ingest 1,284.164 ms and Zstd ingest 380.294 ms versus 496.131 ms and 1,393.707 ms below), so timings must not be used to rank engines without repeated controlled trials.

## Environment, versions, and fixture hashes

| Item | Recorded value |
| --- | --- |
| Platform | Linux x86_64, release `7.0.0-44-generic` |
| Python / SQLite | Python `3.12.3` / SQLite `3.45.1` |
| Zstd (SQLite blocks) | `1.5.5` (`libzstd.so.1`) |
| DuckDB (optional exploratory run) | `2.0.1` via a temporary local Python dependency directory exposed with `PYTHONPATH`; unavailable in the default bounded run |
| redb | Not run: no Python binding or configured benchmark tool in the environment; measurements `null` |
| Dolt | Not run: no executable path supplied; measurements `null`; separate assessment below |
| Fixture manifest digest | `c0d986708fce4d76e1c597d6a8576899c03ad4665cdf6a75207e6d6c57c3b3cf` |
| Logical digest | `50957a9d109fcb83f4669b021267dc02437fc18d815611caf735b7c3ebfe8f33` |
| Page-order digest | `2ccefd5cd26b620d20576e4e7ebf4ad6ae2adc6005b20cced5403a884acd32d3` |
| Script SHA-256 | `514d2a9191c9d998286e6b47a3bdfd25fa0908fb56ea1b587fd6176eb71cb5d1` |

## Storage accounting (raw bytes, counted once)

Default bounded run without optional DuckDB (`standard-smoke`):

| Engine | Status / classification | Counted layout bytes | Main file/Parquet | Replay sidecar | SHM | WAL | dbstat subset of main |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `sqlite-current` | ok / equivalent; production-ready | 446,464 | 413,696 | 0 (inside main) | 32,768 | 0 | true |
| `sqlite-compact` | ok / exploratory prototype | 344,064 | 311,296 | 0 (inside main) | 32,768 | 0 | true |
| `sqlite-zstd-blocks` | ok / exploratory prototype | 225,280 | 192,512 | 0 (inside main) | 32,768 | 0 | true |
| `redb` | unsupported | null | null | null | null | null | null |
| `duckdb-parquet` | unsupported (duckdb not installed) | null | null | null | null | null | null |

Optional local DuckDB 2.0.1 run for historical analysis (not available in the default environment; same fixture digests and script hash): `duckdb-parquet` measured **45,033** counted bytes: `history.parquet` 43,171 bytes (`main`) plus `replay-receipts.json` 1,862 bytes (`replay`); no SQLite SHM and no dbstat attribution. Relative to `sqlite-current` total counted bytes, exploratory layouts are compact −22.9%, SQLite+Zstd blocks −49.5%, and DuckDB/Parquet −89.9%; those percentages compare raw layout bytes only and do not imply production suitability or performance.

SQLite `dbstat` attribution (subset of the counted main file; not added twice):

| Engine | Table bytes | Index bytes | Compressed block bytes | Locator bytes | Replay bytes | Auxiliary bytes | Other bytes | Sum (equals main) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sqlite-current` | 184,320 | 188,416 | 0 | 0 | 16,384 | 24,576 | 0 | 413,696 |
| `sqlite-compact` | 135,168 | 122,880 | 0 | 0 | 16,384 | 36,864 | 0 | 311,296 |
| `sqlite-zstd-blocks` | 16,384 | 28,672 | 36,864 | 69,632 | 16,384 | 24,576 | 0 | 192,512 |

In `sqlite-zstd-blocks`, locator tables (69,632 bytes) and compressed observation blocks (36,864 bytes) live inside the same SQLite file and are counted once as main bytes; dbstat only explains where they sit. In `sqlite-compact`, reference-label/request mappings and blob digests reduce main bytes by 24.8% versus current main bytes, while normalized locator tables and indexes remain explicit.

## Raw single-run fresh-process measurements (milliseconds)

Default bounded run (`PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_compare.py --fixture standard-smoke ...`):

| Engine | Ingest | Random lookup | Page order | Concurrent reader | Backup | Maintenance | Checks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `sqlite-current` | 416.682 | 229.345 | 237.273 | 264.057 | 279.232 | 289.944 | all 6 parity checks true; logical digest true |
| `sqlite-compact` | 496.131 | 254.782 | 240.508 | 269.529 | 408.121 | 286.893 | all 6 parity checks true; logical digest true |
| `sqlite-zstd-blocks` | 1393.707 | 238.703 | 236.245 | 240.187 | 265.207 | 290.538 | all 6 parity checks true; logical digest true |
| `redb` | null | null | null | null | null | null | unsupported; null is never zero |
| `duckdb-parquet` (default) | null | null | null | null | null | null | unsupported (module absent) |

Optional local DuckDB 2.0.1 run (same fixture; fresh processes; exploratory):

| Engine | Ingest | Random lookup | Page order | Concurrent reader | Backup | Maintenance | Classification |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `duckdb-parquet` | 1435.398 | 508.353 | 435.256 | 399.224 | 359.859 | 481.179 | ok / non_equivalent: `concurrent_reader` false (Parquet snapshot replacement is not a transactional commit); other checks true |

The reader in the Parquet concurrency exercise observed a consistent old snapshot while the writer staged a replacement and then observed the committed delta after replacement, but this is a file-swap prototype, not SQLite WAL/transactional semantics, so the parity check is intentionally withheld and the engine is excluded.

## Parity and recommendation gates

| Engine | Logical digest | Random lookup | Page order | Replay | Concurrent reader | Backup/restore | Maintenance preserved | Production recommendation |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `sqlite-current` | true | true | true | true | true | true | true | Eligible baseline |
| `sqlite-compact` | true | true | true | true | true | true | true | Excluded: benchmark-only prototype; A06 approval/production wiring required |
| `sqlite-zstd-blocks` | true | true | true | true | true | true | true | Excluded: benchmark-only prototype; A06 approval/production wiring required |
| `redb` | null | null | null | null | null | null | null | Excluded: unsupported/unmeasured |
| `duckdb-parquet` | true (optional) | true (optional) | true (optional) | true (optional) | false (optional) | true (optional) | true (optional) | Excluded: non-equivalent, exploratory historical analysis only |

- Only `sqlite-current` satisfies the production selection rule: production-ready, full parity, complete required measurements, exact-once storage accounting, and smallest counted bytes among eligible engines.
- `sqlite-compact` and `sqlite-zstd-blocks` are deterministic and parity-complete on the synthetic fixture and show storage headroom, but they are not wired into the production store and have no migration, crash-recovery, long-run retention, or cross-platform qualification; they stay exploratory until A06 decides and additional gates are met.
- `duckdb-parquet` lacks transactional parity and must not win a production recommendation despite its small Parquet footprint.
- `redb` cannot be measured in this Python environment without an explicit isolated benchmark adapter and parity run; no zero-byte or zero-time claim is made.

## Dolt separate assessment

Dolt is assessed separately as a possible versioned task-memory store, not as an observation-history drop-in. No executable was supplied in this environment, so status is `unsupported`, `benchmarked` is false, and every measurement (`ingest_ms`, `random_lookup_ms`, `page_order_ms`, `concurrent_reader_ms`, `backup_ms`, `maintenance_ms`, `storage_bytes`) is `null`. Qualitative assessment: versioned task memory could fit branchable task notes/history, but retention/GC policy, merge behavior, separate process/binary deployment cost, and operational maintenance require a dedicated evaluation; it cannot be adopted from A05 and adds no measurements to this comparison.

## Reproduce

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_v2_a05_*.py' -v
python3 -m unittest discover -s scripts -p 'test_benchmark_macos_cockpit.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_compare.py \
  --fixture standard-smoke --pretty --output /tmp/opencode/storage-v2-a05.json
# Optional exploratory DuckDB run (requires an importable duckdb==2.0.1 in a
# temporary dependency directory; default environment intentionally reports unsupported):
PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=/tmp/opencode/v2-a05-pydeps \
  python3 scripts/storage_v2_compare.py --fixture standard-smoke --pretty \
  --output /tmp/opencode/storage-v2-a05-duckdb.json
git diff --check
```

Named regression tests cover fixture-digest mismatch (`v2_a05_mismatch`), exact-once auxiliary byte accounting and alias rejection (`v2_a05_overhead`), Zstd block accounting/parity and compact parity (`v2_a05_overhead_zstd_blocks`, `v2_a05_compact_parity`), non-equivalent/exploratory exclusion and positive recommendation control (`v2_a05_parity`), unsupported null-never-zero behavior and Dolt assessment (`v2_a05_missing`), plus self-contained responsive light/dark report checks (`test_v2_a05_reports_present_and_self_contained`).

## Evidence hashes (layout files from bounded run)

| Engine | File | Bytes | SHA-256 |
| --- | --- | ---: | --- |
| `sqlite-current` | `history.sqlite` | 413,696 | `682a121efeca9e655f20f9914e36f7ba39ceeb23960b5e9294b57eb40b4f01a2` |
| `sqlite-compact` | `history.sqlite` | 311,296 | `5784659c1036cd69890fae2e424573e0e52d24c824bdc10401904aee03f5f75c` |
| `sqlite-zstd-blocks` | `history.sqlite` | 192,512 | `cf0223df50b1fbd2c7e97addc70d2cdde4216a4a4012e71353a7fc9a57bb8913` |
| optional `duckdb-parquet` | `history.parquet` | 43,171 | `9a9d929b77ad87e0213e64ce554e0e7f17f32d30af6a9438a00336fcc985dcf2` |
| optional `duckdb-parquet` | `replay-receipts.json` | 1,862 | `37fa12025870656790484f62ef4a9060c05df84b6a91b53e884d4dd90ccb0f5c` |

All SQLite layouts also contained the identical 32,768-byte `history.sqlite-shm` sidecar (SHA-256 `fd4c9fda9cd3f9ae7c962b0ddf37232294d55580e1aa165aa06129b8549389eb`) and 0-byte `history.sqlite-wal` file (SHA-256 `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`), counted once.

## Open risks and limitations

- Synthetic `standard-smoke` only; no private/operator histories, no sustained load, no retention/GC soak, no cross-platform (macOS/Windows) or cross-version measurement.
- Single fresh-process sample per operation includes interpreter startup and filesystem sync noise; repeat with controlled timing before drawing performance conclusions.
- `sqlite-compact` and `sqlite-zstd-blocks` are Python benchmark-only layouts; no production schema migration, locking, crash recovery, retention, or reader/writer wiring was changed.
- `duckdb-parquet` has no transactional concurrent-writer parity and its Parquet maintenance/concurrency behavior is exploratory only.
- `redb` needs an isolated benchmark prototype/tool before comparative claims; Dolt needs a separate versioned-task-memory evaluation including retention and deployment cost.
- Fresh-process concurrency uses two child processes around a synthetic delta batch; it is not a stress test of many writers/readers or long WALs.

[Markdown source](v2-engine-comparison.md)
