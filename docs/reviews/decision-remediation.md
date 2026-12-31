# Decision Home remediation final report (FIX-7)

**Date:** 2026-12-31  
**Ticket:** `agenturm-8gr.48` (FIX-7 · Freeze and requalify remediation candidate)  
**Local branch:** `decision-home/8gr-remediation`  
**Integration worktree:** `/home/abhishekash/abhi-codes/agentic/agenturm-decision-home/wt-remediation`  
**Validated product/test SHA:** `ea359cbcd1275ab4830edf629b1535a1ba9ccdc7`  
**Pinned baseline:** `9d65937daff73dcfde59098bef606e9613b1aa3f`  
**Host:** Linux 7.0.0-44-generic x86-64 · 11th Gen Intel Core i7-1165G7 @ 2.80 GHz (8 logical CPUs) · 16,449,536,000 B RAM · `agenturm 0.3.32`  
**Scope:** local-only remediation qualification. No push, PR, remote, release, CI dispatch, or `main` merge was performed. All measurements and acceptance results are synthetic/automated; no human or live qualification was run. This report is a docs-only follow-up after the validated product/test SHA.

## Bottom line

The remediation candidate **passes every pre-registered automated B8/E3 startup, RSS, responsiveness, input-thread, and live-refresh gate** at `ea359cbc` while keeping the pinned baseline and harness thresholds unchanged.

- All **8 of 8** matched small/large cold-p50 and warm-p95 startup/RSS metrics are within the **≤10%** regression budget; only one metric (large cold RSS) is above baseline, at **+2.775%**.
- Default Decision Home now paints a decoded selectable row at **10.24 ms warm / 12.37 ms cold median** on the small fixture (time-to-useful probe), while complete evidence follows at **72.95 ms warm / 142.98 ms cold median**.
- Scroll key-to-paint p95 is **2.97–3.37 ms** small and **2.86–3.09 ms** large (gate `<100 ms`), with **0** non-terminal reads on the input thread.
- Live refresh regressions pass **12/12**: committed updates appear without `R`, paused collectors do not leak updates or cycles, and an idle Decision Home measured **0 logical read bytes**, **0.238% CPU**, **0 FD delta**, and **0 repaints** over 4.2 s in the live-refresh idle case.
- Full validation passes: formatting, workspace clippy, locked workspace tests, **132/132** terminal acceptance rows, **12/12** live-refresh rows, **9/9** decision boundaries, **10/10** artifact identity, parity self-check **6/6**, and compatibility drift check **exit 0**.

**Release disposition:** this is still a **local remediation candidate**, not a release recommendation. Human gates F2/F3 and native/live evidence remain untested and open; F2/F3/P1–P4 and the epic remain open. See [Limitations and untested gates](#limitations-and-untested-gates).

## Status at a glance

| Area | Result | Evidence |
| --- | --- | --- |
| Formatting | **PASS** | `cargo fmt --all -- --check` exit 0 |
| Workspace clippy | **PASS** | `cargo clippy --workspace --all-targets --locked -- -D warnings` exit 0 |
| Locked workspace tests | **PASS** | `cargo test --workspace --locked -- --test-threads=1` with runtime binaries: **2937 passed, 0 failed, 30 ignored** (`/tmp/opencode/rem-final-workspace-test.log`) |
| E1 terminal acceptance | **PASS** | `decision_acceptance.py`: **132/132** rows; required gates all 0; suites 42/42, 12/12, 54/54, 24/24 |
| FIX-5 live refresh/resource regressions | **PASS** | `decision_live_refresh.py`: **12/12** cases, 0 failed/errors; idle budgets passed |
| E2 privacy/extension boundaries | **PASS** | `decision_boundaries`: **9/9** passed |
| R1 artifact identity | **PASS** | `decision_artifact_identity`: **10/10** passed |
| B8 harness parity | **PASS** | `decision_load_parity.py --self-check`: **6/6** checks passed |
| R2 compatibility drift | **PASS** | `decision_compatibility.py --check` exit 0; 0 live-qualified cells |
| E3 startup/RSS budget | **PASS** | All 8 small/large metrics ≤10% regression; matched release reports `overall=pass`, eligible `True` |
| Scroll / input-thread gates | **PASS** | Scroll p95 2.86–3.37 ms; non-terminal input-thread reads 0; paused collector 0 cycles |
| Human/live gates (F2, F3) | **NOT RUN** | Manual tickets `agenturm-8gr.33`, `.34` remain open |
| Later follow-ons (P1–P4) | **UNTOUCHED** | `agenturm-8gr.35`–`.37`, `.41` remain open; epic remains open |

## Exact builds, binaries, and evidence identity

| Build | Source | Profile | Size (B) | SHA-256 |
| --- | --- | --- | ---: | --- |
| Baseline `agenturm` | `9d65937d` (pinned baseline) | release | 32,470,688 | `7e4e15c5439b7efae8ec812ebb4e5f30b364e88a0e89571c2215c1dba3a093c9` |
| Candidate `agenturm` | `ea359cbc` (final tree) | release | 30,222,576 | `79523311fdc9cb594e6956845e87a37dd7cf607195e57f42fd07b029d4b71146` |
| `agenturm-plugin-host` | both release builds | release | 891,064 | `16c9eb4dd8c5126ffda519673949f5c3047b3243a3918bc80348199b05645155` |
| Candidate debug `agenturm` (acceptance/live archive) | `ea359cbc` | debug | 378,652,112 | `a9c5cf6c7074c814158cea460905150232934e9b773b6a9dabc2778a44760c6d` |
| Candidate debug `agenturm-plugin-host` | `ea359cbc` | debug | 12,046,360 | `b03d7b034fa9e592ef66a5e88a721fcea2f9cb64ff289ccf1a83b32d23b839aa` |
| Standalone synthetic fixture adapter | fixture workspace | debug | 10,997,208 | `fcf33461b6465f47d995154f4f67a09c9410377c094ff7c3686456b1bcb94f5c` |

The candidate release binary was built from the final tree with the committed release profile in `Cargo.toml`: **thin LTO**, **`codegen-units = 1`**, and **`opt-level = "z"`**. The final release copy is `/tmp/opencode/rem-final-release/release/agenturm`; its SHA-256 matches the binary recorded in the large candidate report (built at `/tmp/opencode/rem-lto-target/release/agenturm` before being copied to the retained final path). The baseline release copy is `/tmp/opencode/rem-baseline-release-target/release/agenturm`.

```sh
# Candidate release build (external target; run from the integration worktree)
CARGO_TARGET_DIR=/tmp/opencode/rem-lto-target \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --release -p agenturm-app --bin agenturm --locked

# Candidate debug/runtime binaries used for acceptance, live refresh, boundaries/artifact/prompt tests
CARGO_TARGET_DIR=/tmp/opencode/agenturm-8gr-target-integration \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --workspace --bins --locked
```

The pinned baseline release build was produced earlier from `9d65937daff73dcfde59098bef606e9613b1aa3f` with the same host/toolchain using the same release profile (its `agenturm` SHA-256 is recorded above and matches the profile report). The plugin host is byte-identical between baseline and candidate.

## Matched workload method and fixtures

All performance numbers come from the unmodified committed `scripts/usability/decision_load.py` (no threshold, sample-size, workload, or baseline changes). Both runs used the **decision-bearing** workload, `seed=35035`, `80x24` PTY, `collector_interval_ms=100`, `cold_runs=5`, `warm_runs=20`, `warmup_runs=1`, and default scenarios (`start_cold`, `start_warm`, `idle_archive`, `idle_collector`, `scroll_ingest`, `scroll_paused_collector`, `input_thread_probe`).

| Workload | Observations / sessions / sources | DB size (B) | Seed seconds | Fixture digest | Candidate report |
| --- | --- | ---: | ---: | --- | --- |
| Small | 20,000 / 200 / 4 | 14,540,800 | 3.390 | `07b39a21cfcc0fe69916beaafe2331790f0973b2b8dda8478059af9c3cdf37a4` | `/tmp/opencode/rem-candidate-small-final.json` |
| Large | 1,000,000 / 400 / 16 | 705,556,480 | 286.391 | `f831830188b01da19ffbdb1ded00ac48c007d1337116a7250982261404143bb5` | `/tmp/opencode/rem-candidate-large-nocorr.json` |

Matched baseline reports are `/tmp/opencode/rem-baseline-small-final.json` and `/tmp/opencode/rem-baseline-large-final.json`. Both candidate reports have `gates.overall = pass`, `gates.run_eligible_for_candidate_claims = true`, and comparable host/parameter/workload metadata. Cold runs call `posix_fadvise(POSIX_FADV_DONTNEED)` on history DB/WAL/SHM before each launch (executable/shared libraries and filesystem metadata stay warm; root `drop_caches` is not used). Warm runs use one unmeasured warmup followed by 20 measured launches. Startup latency is spawn-to-first decoded selectable `›` row; RSS is VmHWM at roster observation. The report records 90% percentile-bootstrap CIs for p95 timing and raw sample ranges; RSS medians/p95 use the recorded VmHWM samples.

```sh
# Candidate small (final release binary)
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_load.py \
  --binary /tmp/opencode/rem-final-release/release/agenturm \
  --bin-dir /tmp/opencode/rem-final-release/release \
  --workload-definition decision-bearing --sizes small \
  --baseline /tmp/opencode/rem-baseline-small-final.json \
  --label candidate-small-final-ea359cbc \
  --report /tmp/opencode/rem-candidate-small-final.json

# Candidate large (same final SHA; report metadata path was the external build dir)
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_load.py \
  --binary /tmp/opencode/rem-lto-target/release/agenturm \
  --bin-dir /tmp/opencode/rem-lto-target/release \
  --workload-definition decision-bearing --sizes large \
  --baseline /tmp/opencode/rem-baseline-large-final.json \
  --label candidate-large-nocorr \
  --report /tmp/opencode/rem-candidate-large-nocorr.json --seed-timeout-s 1800
```

## Startup and RSS: all eight matched metrics

The `≤10%` gate compares candidate against the pinned baseline on the same host/workload. Negative deltas are improvements (lower latency/RSS); the gate threshold is baseline × 1.10.

| Fixture / metric | Baseline | Candidate | Delta | Budget result | Uncertainty / spread |
| --- | ---: | ---: | ---: | --- | --- |
| Small cold startup p50 | 16.314 ms | 12.952 ms | **−20.611%** | PASS | n=5; candidate 12.418–16.954 ms (MAD 0.534); baseline 16.236–16.973 ms |
| Small cold RSS p50 | 17,862,656 B (17.035 MiB) | 16,695,296 B (15.922 MiB) | **−6.535%** | PASS | n=5; candidate 16,474,112–16,744,448 B; baseline 17,547,264–18,030,592 B |
| Small warm startup p95 | 15.605 ms | 14.491 ms | **−7.140%** | PASS | n=20; p95 CI90 [12.752, 15.351] ms; candidate range 10.339–15.351 ms |
| Small warm RSS p95 | 18,153,472 B (17.312 MiB) | 16,744,448 B (15.969 MiB) | **−7.762%** | PASS | n=20; candidate range 16,523,264–16,752,640 B; baseline range 17,674,240–18,587,648 B |
| Large cold startup p50 | 15.155 ms | 14.507 ms | **−4.278%** | PASS | n=5; candidate 14.431–20.999 ms (MAD 0.076); baseline 14.664–20.229 ms |
| Large cold RSS p50 | 16,089,088 B (15.344 MiB) | 16,535,552 B (15.770 MiB) | **+2.775%** | PASS | n=5; candidate 16,457,728–16,568,320 B; baseline 15,970,304–17,735,680 B |
| Large warm startup p95 | 15.404 ms | 13.676 ms | **−11.223%** | PASS | n=20; p95 CI90 [11.140, 13.979] ms; candidate range 10.621–13.979 ms |
| Large warm RSS p95 | 18,710,528 B (17.844 MiB) | 16,625,664 B (15.855 MiB) | **−11.143%** | PASS | n=20; candidate range 16,359,424–16,650,240 B; baseline range 18,087,936–18,763,776 B |

Only large cold RSS regressed versus baseline, by **+2.775%** (well inside the +10% budget). Large cold RSS p50 candidate spread is tight (16.46–16.57 MB), while baseline has one 17.74 MB outlier; the baseline median remains the gate reference. Small warm p95 is the narrowest latency improvement at −7.140%, still inside budget. Raw sample arrays and bootstrap CIs are preserved in the reported JSON files; report metadata records host load averages at run start/end (`small candidate 3.335 → 2.388`; `large candidate 1.888 → 1.052`), and the host was otherwise quiet during timing.

**Before/after context:** the F1 candidate (`b744c61f` / D2 `b744c61f` evidence in [decision-candidate.md](decision-candidate.md)) failed all eight startup/RSS metrics (e.g. small cold 207.53 ms vs 15.56 ms baseline; large cold 1739.36 ms vs 21.75 ms; large warm RSS 39.83 MiB vs 17.37 MiB). Those historical numbers came from a different run/host window and are context only; the table above is the final matched baseline-versus-candidate requalification at `ea359cbc`.

### Logical/physical startup reads

| Metric | Small baseline | Small candidate | Large baseline | Large candidate |
| --- | ---: | ---: | ---: | ---: |
| Cold logical reads p50 (`rchar`, B) | 385,949 | 164,625 | 533,305 | 250,629 |
| Cold physical reads p50 (`read_bytes`, B) | 364,544 | 180,224 | 606,208 | 311,296 |
| Warm logical reads p50 (`rchar`, B) | 504,733 | 164,625 | 840,605 | 250,629 |
| Warm physical reads p50 (`read_bytes`, B) | 0 | 0 | 0 | 0 |

The summary path now reads only the sparse lifecycle index for the bounded session page; it no longer performs 24×500 observation fan-out before the first useful row. The new monotonic `observation_corrections` metadata flag lets freshly seeded/never-corrected stores skip per-session correction index probes while older stores and stores that have admitted a correction keep the full checks; snapshot/retirement semantics remain intact.

## Responsiveness, input-thread, idle, and paused-collector evidence

All numbers below are from the same final matched candidate reports; baseline values are shown for context. Both builds were release.

| Gate / measurement | Small baseline | Small candidate | Large baseline | Large candidate | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| Scroll p95, active ingest (ms) | 2.765 | **2.973** (CI90 [2.846, 3.439]) | 2.491 | **3.091** (CI90 [2.990, 4.732]) | PASS (`<100`) |
| Scroll p95, paused collector (ms) | 2.526 | **3.368** (CI90 [3.118, 5.473]) | 3.706 | **2.858** (CI90 [2.753, 2.911]) | PASS (`<100`) |
| Input-thread non-terminal reads | 0 | **0** (12 terminal/IPC reads) | 0 | **0** (12 terminal/IPC reads) | PASS (`0`) |
| Paused collector cycles | 0 | **0** | 0 | **0** | PASS |
| Paused collector CPU | 0.0% | **0.0%** | 0.0% | **0.0%** | PASS |
| `idle_collector` refresh cycles over 5 s | 49 (9.799/s) | **48 (9.600/s)** | 43 (8.599/s) | **43 (8.599/s)** | No storm |
| `idle_collector` collector logical reads | 19,992 B | **19,584 B** | 70,864 B | **70,864 B** | No source advance |
| `idle_archive` UI screen changes / paint events | 2 / 2 | **0 / 0** | 2 / 2 | **1 / 1** | PASS (no periodic repaint) |

The `scroll_ingest` and `scroll_paused_collector` scenarios demonstrate that scrolling stays responsive under active collector ingestion and when the separate collector is `SIGSTOP`ped; the paused collector emits zero refresh reports and zero CPU during the window. The `input_thread_probe` traces the cockpit main/input thread over scrolling and observed **0** history/WAL/SHM/source/config/non-terminal reads (threshold 0).

**Idle archive note (measured honestly):** on the small fixture, candidate `idle_archive` over 5 s measured 4,096 logical read bytes (819 B/s), 0.2% CPU, 0 physical reads, 0 FD delta, 0 UI paints, and 0 screen changes (baseline 0 B, 0.0%). On the 1M-observation large fixture, candidate `idle_archive` measured **73,764,864 logical read bytes (43,937,792 physical)**, 7.4% CPU, 218.996 wakeups/s, 1 paint / 1 screen change, and **0 FD delta** over 5 s; baseline large measured 8,192 B, 0.2% CPU, 2 paints. This large-fixture delta is a **one-time post-first-paint progressive full-evidence hydration** (bounded 24×500 observation window) completing inside the 5 s idle observation window, not a periodic refresh storm: there are no repeated paints or FD changes, the process quits cleanly, and the live-refresh idle budget (0 read bytes, 0.238% CPU, 0 FD delta, 0 paints over 4.2 s) passes on the post-hydration archive fixture. It is recorded here as a residual observation rather than hidden; it does not change the pre-registered startup/RSS gates.

### Time to useful evidence

PTY probe `/tmp/opencode/time_to_useful.py` on the retained matched small fixture (`/tmp/opencode/rem-final-small-run/fixtures/small`), 5 runs per mode. First selectable is the first decoded `›` row; complete evidence is the first frame after pending/loading copy clears.

| Mode | First selectable median [min–max] | Complete evidence median [min–max] | Gap (median) |
| --- | ---: | ---: | ---: |
| Warm | **10.238 ms** [9.037–10.617] | **72.945 ms** [68.745–74.233] | 62.707 ms |
| Cold | **12.372 ms** [11.543–14.026] | **142.977 ms** [132.066–148.012] | 130.605 ms |

Raw probes: `/tmp/opencode/rem-time-to-useful-warm.json`, `/tmp/opencode/rem-time-to-useful-cold.json`. The default Home therefore becomes useful (selectable owner/row) promptly, while full evidence arrives progressively without blocking the input thread. The summary path shows honest pending copy until full evidence; brief intermediate summaries on tiny pages are suppressed so usage-only histories keep the capture-attention banner rather than a false “No runs need review”.

## What changed in remediation

- **FIX-1 — profile (closed):** recorded the E3 startup/RSS/archive-read and hidden-refresh baseline in [decision-remediation-profile.md](decision-remediation-profile.md) / [.html](decision-remediation-profile.html).
- **FIX-2 — bounded summary and indexed reads (closed):** added `query_decision_summary` and bounded `query_decision_observation_window` in `agenturm-store`, using the sparse lifecycle/observation indexes and fixed prepared statements over bounded keys, preserving exact snapshot/retirement/correction semantics, legacy/compat paths, and compact-store support. Added the monotonic `observation_corrections` metadata flag for provably correction-free stores.
- **FIX-3 — progressive DecisionLoader and UI (closed):** progressive summary publish/replace/fallback, rendezvous reader lane, bounded summary and full-page enrichment; pending copy, tiny-page flash suppression, full-result selection adoption only when untouched, selection-context layout preservation, and capture-attention handling for usage-only histories.
- **FIX-4 — live refresh coordinator (closed):** pure refresh coordinator and history watcher wiring; committed changes refresh Decision Home without manual `R`; stale responses are ignored; paused collectors do not trigger updates; no roster refresh storm while Home is active.
- **FIX-5 — live refresh/resource harness (closed):** independent black-box PTY/resource regressions in `scripts/usability/decision_live_refresh.py` (12 cases covering late wait/resolution/failure/retry, same-title owners, worker ambiguity, paused/resume, bursts/out-of-order, owner change, denied/revoked content, detail return/restore, 25+ sessions/501+ events bounded disclosure, and idle budgets).
- **FIX-6 — stock harness parity + workload definitions (closed):** `decision_load.py` now supports explicit `usage-only` (honest `no_selectable_rows` capture-attention state) and `decision-bearing` workloads; parity self-check passes 6/6 with unchanged thresholds/sample sizes and matched fixture digest/counts.
- **FIX-7 — freeze/requalify (this report):** final source freeze at `ea359cbc`, full automated requalification, release profile/code-footprint tuning, and honest report.

Preserved behavior: exact-owner selection/position/reviewed state, classic mode (`AGENTURM_CLASSIC_HOME=1`), legacy opt-in (`AGENTURM_EVIDENCE_INBOX=1`), saved-history `--db` mode, privacy/canary boundaries, no extra capture/Git/provider branches, and no schema migration for existing histories (only fresh-store metadata key; older stores keep full correction checks).

## Validation commands and results at `ea359cbc`

All logs/archives referenced below are outside the repository under `/tmp/opencode`; the worktree was clean at the validated SHA when the evidence archives were produced.

```sh
cd /home/abhishekash/abhi-codes/agentic/agenturm-decision-home/wt-remediation

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# Runtime binaries for env-gated process/prompt tests (same configured-collection setup as CI)
export AGENTURM_RUNTIME_PLUGIN_HOST=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-plugin-host
export AGENTURM_RUNTIME_APP=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm
export AGENTURM_RUNTIME_PI_ADAPTER=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-pi-harness
export AGENTURM_RUNTIME_CODEX_ADAPTER=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-codex-harness
export AGENTURM_RUNTIME_CLAUDE_ADAPTER=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-claude-harness
export AGENTURM_RUNTIME_KIRO_ADAPTER=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-kiro-harness
export AGENTURM_RUNTIME_OPENCODE_ADAPTER=/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm-opencode-harness
export AGENTURM_RUNTIME_STANDALONE_ADAPTER=/tmp/opencode/standalone-harness-target/debug/standalone-test-harness
export AGENTURM_TEST_PYTHON=/tmp/opencode/agenturm-pyte-venv/bin/python

cargo test --workspace --locked -- --test-threads=1

UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_acceptance.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
  --expected-sha ea359cbcd1275ab4830edf629b1535a1ba9ccdc7 \
  --output-json /tmp/opencode/rem-final-acceptance.json \
  --output-md /tmp/opencode/rem-final-acceptance.md

UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_live_refresh.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
  --output-json /tmp/opencode/rem-final-live-refresh.json \
  --output-md /tmp/opencode/rem-final-live-refresh.md

cargo test --locked -p agenturm-app --test decision_boundaries -- --test-threads=1
cargo test --locked -p agenturm-app --test decision_artifact_identity -- --test-threads=1

UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_load_parity.py --self-check \
  --binary /tmp/opencode/rem-final-release/release/agenturm \
  --baseline-binary /tmp/opencode/rem-baseline-release-target/release/agenturm

python3 -B scripts/usability/decision_compatibility.py --check
```

Results:

- **Formatting:** exit 0.
- **Clippy:** exit 0 (`finished dev profile`; no warnings with `-D warnings`).
- **Locked workspace tests:** **2937 passed, 0 failed, 30 ignored** (`/tmp/opencode/rem-final-workspace-test.log`). The run used runtime binaries and the synthetic standalone harness, plus `AGENTURM_RUNTIME_EXTENSION_FIXTURE`; `--test-threads=1` was used because parallel workspace test child-process fork/orphan inheritance causes transient writer-lease `WouldBlock` flakes in unrelated tests. Ignored entries are opt-in benchmarks, manual macOS GUI helpers, and explicit real-PTY tests, not counted as passes.
- **Acceptance:** **132/132** rows passed, 0 failed; `decision_home_journey_matrix` 42/42, `classic_baseline_control` 12/12, `er12_cockpit_regression` 54/54, `acceptance_routes` 24/24. Required gates all 0 (`wrong_owner_jumps`, `false_verified_outcomes`, `broken_back`, `hidden_verification_gaps`, `raw_id_leaks_in_ordinary_views`); observed recovery/chronology/state-mutation gates all 0; `gate_status: PASS`; evidence class automated synthetic PTY only. Archive `/tmp/opencode/rem-final-acceptance.json` + `.md`.
- **Live refresh:** **12/12** cases passed, 0 failed/errors; idle metrics `io_logical_read_bytes_delta=0`, `cpu_percent=0.238`, `open_fds_delta=0`, `screen_changes_delta=0`, `paint_events_delta=0` over 4.2 s (`/tmp/opencode/rem-final-live-refresh.json` + `.md`).
- **Decision boundaries:** **9/9** passed (`/tmp/opencode/rem-final-boundaries.log`).
- **Artifact identity:** **10/10** passed (`/tmp/opencode/rem-final-artifact.log`).
- **Parity:** **6/6** passed; usage-only aggregate reports `no_selectable_rows` without timeout; decision-bearing fixture digest/counts match across baseline and candidate builds (`/tmp/opencode/rem-final-parity.log`).
- **Compatibility drift:** exit 0; 6 providers/78 ER cells, **0 live-qualified**, 48 synthetic-only, 15 unsupported, 15 unknown; candidate 9-category matrix 7 rows / 0 supported / 0 partial / 8 unsupported / 55 unknown; release `0.3.32` 63 unknown; committed compatibility docs match generator output (`/tmp/opencode/rem-final-compat.log`).
- **Performance:** candidate small and large reports both `overall=pass`, `run_eligible_for_candidate_claims=true`; all eight metrics above; scroll/input/paused gates all pass; see `/tmp/opencode/rem-candidate-small-final.json`, `/tmp/opencode/rem-candidate-large-nocorr.json`, and matched baseline reports.

### Classic/legacy compatibility proof

The acceptance run includes 12/12 classic baseline control rows under `AGENTURM_CLASSIC_HOME=1` and 54/54 ER-12 cockpit regression rows under classic fallback, plus 24/24 acceptance routes across sizes/modes. Live refresh and boundary suites exercise the decision-first Home, selected-owner/position restoration, privacy restrictions, and content grant/revoke boundaries. Existing classic-only PTY suites in the workspace deliberately opt into `AGENTURM_CLASSIC_HOME=1`; default decision-first behavior is covered by the acceptance matrix and live-refresh regressions.

## Limitations and untested gates

These gaps are not hidden or waived:

1. **F2 real blinded developer pilot (`agenturm-8gr.33`) — not run.** No participants, diary entries, comparison scorecards, human timings, or productivity/speed claims exist. All acceptance/performance/refresh evidence is automated synthetic PTY replay.
2. **F3 native return on supported systems (`agenturm-8gr.34`) — not run.** No native macOS/Windows terminal, pasteboard/OSC backend, real provider handoff, live route verification, or native GUI run was performed. Saved-history routes remain read-only fallback; no native command is auto-executed.
3. **R2 live qualification remains zero.** Bundled/configured descriptors report 6 providers / 78 cells with **0 live-qualified**; candidate 9-category matrix has 8 unsupported and 55 unknown; release `0.3.32` has 63 unknown; Kiro permissions remain unknown/unrun. Synthetic fixtures are never live qualification.
4. **Platform/harness scope:** Linux + pyte PTY renderer only; other terminal font/wrap implementations, real native prompt reading, external configured process collection, live remote/broker auth/transport, scheduled retention/time-expiry, physical legacy schema fixtures, and non-Linux/macOS platforms were not exercised here. Acceptance/debug evidence is not a release build; performance evidence is release-only on this host.
5. **Large fixture idle hydration:** the 1M-observation `idle_archive` window includes one-time post-first-paint full-evidence hydration (73.8 MB logical / 43.9 MB physical over 5 s, 7.4% CPU, 0 FD delta, no repeated paint). It is not a refresh storm; the post-hydration live-refresh idle budget passes, and startup/RSS gates pass. It is reported as a residual measurement rather than omitted.
6. **No scope expansion:** evaluation imports only, structural OTLP inspection only, no automatic instrumentation, no experiment execution, no CI substitute, and no productivity guarantee. Remote/broker callers keep classic limited reader behavior. Exports are not redacted; retention is logical deletion, not guaranteed secure erasure. Native prompt reading on Linux/macOS remains independent of tool grants; revocation blocks tool payload kinds without erasing native logs/history.
7. **No release/push/merge:** the branch remains local-only; `main` and remote branches were not modified. F2/F3, P1–P4 (`agenturm-8gr.35`–`.37`, `.41`), and the epic (`agenturm-8gr`) remain open.

## Beads status

Closed remediation tickets: `agenturm-8gr.42` (FIX-1), `.43` (FIX-2), `.44` (FIX-3), `.45` (FIX-4), `.46` (FIX-5), `.47` (FIX-6), and `.48` (FIX-7; closed with this report). Open: epic `agenturm-8gr`; manual/later gates `.33` (F2), `.34` (F3), `.35` (P1), `.36` (P2), `.37` (P3), `.41` (P4). No manual/later ticket was dispatched or closed.

## Launch, classic fallback, and rollback

```sh
# final retained release binary
/tmp/opencode/rem-final-release/release/agenturm --version   # agenturm 0.3.32

# default decision-first Home on a saved archive (read-only saved mode)
/tmp/opencode/rem-final-release/release/agenturm cockpit --db ./history.sqlite

# default decision-first Home with live managed collection
/tmp/opencode/rem-final-release/release/agenturm

# classic fallback
AGENTURM_CLASSIC_HOME=1 /tmp/opencode/rem-final-release/release/agenturm

# legacy evidence-inbox opt-in (takes startup precedence)
AGENTURM_EVIDENCE_INBOX=1 /tmp/opencode/rem-final-release/release/agenturm cockpit --db ./history.sqlite
```

- **Default Home:** decision-first Home; saved `--db` mode shows saved-only status and does not discover live providers or probe worktrees.
- **Classic/legacy:** unset `AGENTURM_CLASSIC_HOME` to return to decision-first Home; `AGENTURM_EVIDENCE_INBOX=1` keeps the legacy opt-in path; remote/broker callers keep the classic limited reader.
- **Rollback:** unset the env switch or launch the previous binary against the same history. No existing-history schema migration is required; decision bookmarks/visit state remain additive sidecars alongside the history and should be left in place to preserve reviewed baselines. Read-only/damaged sidecars fail closed with a notice.
- **Privacy-safe operation:** opening Home does not collect, grant, probe a live route, or execute commands. Use `x` to preview exports before exporting; exports may contain sensitive recorded text. Use `#` for technical provenance behind receipt hops.

## References

- [Remediation profile report (FIX-1)](decision-remediation-profile.md) · [offline HTML](decision-remediation-profile.html)
- [F1 candidate validation and historical blockers](decision-candidate.md) · [offline HTML](decision-candidate.html)
- [E3 responsiveness baseline](decision-performance.md) · [offline HTML](decision-performance.html)
- [R2 runtime compatibility matrix](decision-compatibility.md) · [offline HTML](decision-compatibility.html)
- [Usage guide](../usage.md) · [offline HTML](../usage.html) · [README](../../README.md) · [offline HTML](../../README.html)
- Evidence archives: `/tmp/opencode/rem-candidate-small-final.json`, `/tmp/opencode/rem-candidate-large-nocorr.json`, `/tmp/opencode/rem-baseline-small-final.json`, `/tmp/opencode/rem-baseline-large-final.json`, `/tmp/opencode/rem-final-acceptance.json`, `/tmp/opencode/rem-final-live-refresh.json`, `/tmp/opencode/rem-time-to-useful-warm.json`, `/tmp/opencode/rem-time-to-useful-cold.json`
- Harnesses: `scripts/usability/decision_load.py`, `scripts/usability/decision_live_refresh.py`, `scripts/usability/decision_acceptance.py`, `scripts/usability/decision_load_parity.py`, `scripts/usability/decision_compatibility.py`
