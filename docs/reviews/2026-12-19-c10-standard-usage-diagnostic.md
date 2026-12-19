# C10 standard usage completeness diagnostic

**Result:** the opt-in test readers returned all **19,924 current reports** with exact V1/compact parity. The normal readers still stop at 16,384 and correctly report partial coverage. This diagnostic does not qualify C10 or establish a production-safe read budget.

## What was measured

The canonical standard fixture admitted 20,000 observations from two sources with seed `35035`. Its 76 corrections supersede earlier revisions, leaving 19,924 current reports. Both stores used the same unpruned fixture, WAL/FULL, default 4 KiB pages, and producer batch order. The test read the same seven-day window in each store.

| Reader | Default reports | Diagnostic reports | Diagnostic scan limited | Raw page queries | Raw SQLite VM steps |
|---|---:|---:|---|---:|---:|
| V1 | 16,384 | 19,924 | No | 312 | 19,531,563 |
| Compact | 16,384 | 19,924 | No | 316 | 1,085,169 |

Both opt-in readers use 64-row keyset pages with an explicit 65,536-row budget. V1's budget counts eligible rows returned by SQLite; compact also counts raw candidates (20,000 observed, including superseded revisions). An explicit timestamp upper bound for later V1 pages reduced raw VM work from 35,065,283 to 19,531,563 steps (44.3%) without changing the exact tuple cursor or results. The VM counters are not elapsed time or a hard VM budget. The V1 first and continuation pages use the usage-time index and correlated revision and scope predicates; the counted work remains higher than compact despite similar page counts. These plans and this fixture do not prove bounded physical work for arbitrary sparse scopes or deep pinned histories.

The extra read is reported separately from the default usage result. It does not change qualification, production dispatch, retention, or the default report limit. The full-order storage comparison remains below 50%. The small-budget control checks that both diagnostic paths continue reporting partial coverage when they cannot cover the full window.

## Reproduce

```sh
AGENTURM_C10_STANDARD_USAGE_DIAGNOSTIC=1 \
AGENTURM_C10_OUTPUT_DIR=/absolute/new/synthetic-output \
  cargo test --locked -p agenturm-store --lib c10_disk_qualification_runner -- --ignored --nocapture
```

In `report.json`, find the standard profile's `standard_usage_diagnostic`, separate from `read_equivalence.c09_usage_projection`. Only synthetic test data is needed. The retained final run is `/tmp/opencode/agenturm-c10-standard-seek.4xHHrr/run/report.json`.
