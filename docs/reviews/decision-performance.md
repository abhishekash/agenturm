# Decision-first Home candidate responsiveness (E3)

**Date:** 2026-12-30\
**Ticket:** `agenturm-8gr.29` (E3) · **Ownership:** this report only\
**Pinned baseline:** `9d65937daff73dcfde59098bef606e9613b1aa3f`\
**Candidate:** `b744c61f91d2d710d8725c60701812af5817dfcd`\
**Host:** Linux 7.0.0-44-generic x86-64 · Intel Core i7-1165G7 @ 2.80 GHz (8 logical CPUs) · 16,449,536,000 bytes RAM · rustc/cargo 1.100.0 · Python 3.13.5 · pyte 0.8.2\
**Scope:** synthetic, local, release-build PTY measurements only. No operator archive, native transcript, network, live provider, or human timing was used. Automated PTY results are not human results and support no productivity claim.

## Status

| Gate or check | Result | Measured outcome |
| --- | --- | --- |
| Matched comparable release pair | **MET** | Both release binaries, identical host/kernel/CPU, seed `35035`, width `80`, height `24`, collector interval `100 ms`, fixture digests matched. `decision_load.evaluate_gates` reports `comparable: true`. |
| p95 key-to-paint under ingestion and paused collector (< 100 ms) | **MET** | Candidate: small `12.44 ms` / `2.99 ms`; large `3.22 ms` / `2.58 ms`; n = 40 keys per scenario, 90% bootstrap CI upper bounds `12.99 ms` / `3.31 ms` (small) and `4.71 ms` / `3.09 ms` (large). Baseline also passed. |
| No cockpit input-thread non-terminal reads during scroll probe | **MET** | `strace -ff -ttt -yy` on the main thread: `0` non-terminal reads for both baseline and candidate (12 terminal/IPC reads; small workload). |
| Startup/RSS regression versus baseline (<= 10%) | **OUTSTANDING GATE — FAIL** | All eight pre-registered metrics fail: cold p50 startup `+1233.5%` (small) / `+7896.7%` (large); warm p95 startup `+739.5%` (small) / `+1458.8%` (large); cold p50 RSS `+50.0%` / `+177.3%`; warm p95 RSS `+46.9%` / `+129.3%`. |
| Paused collector isolation | **MET** | Both builds: collector state `T`, `0` refresh cycles, `0.0 s` collector CPU delta during pause window; `observations_delta == 0`; paused check `passed: true`. |
| Idle archive / collector budgets (proposed, see below) | **PARTIAL** | Archive idle CPU `0.4%` / `0.6%` and `0` decoded paints (within proposed <=1% CPU and no periodic paint gate), but candidate performs hidden background reads (~1.06 MiB small, ~2.86 MiB large over the 5 s archive window) and holds `+2` file descriptors; see blockers. Collector idle cycles match 100 ms cadence (46–48 in 5 s); collector CPU `0.8%` / `2.2%` versus `0.4%` / `1.8%` baseline. |
| Release decision | **BLOCKED** | Startup/RSS gate is an explicit outstanding release blocker. Do not waive; the failing path needs resolution before candidate performance claims. |

The gate evaluator over the merged full report returns `overall: failures_present`, `run_eligible_for_candidate_claims: true`; the failure is confined to the startup/RSS regression gate. No existing threshold was lowered.

## Builds, binaries, and method

Release builds were compiled separately in external target directories, never in existing checkouts:

```sh
# candidate
CARGO_TARGET_DIR=/tmp/opencode/agenturm-8gr-target-e3-candidate \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --release -p agenturm-app --bin agenturm \
  -p agenturm-plugin-host --bin agenturm-plugin-host --locked

# pinned baseline (disposable git archive extraction)
git archive 9d65937daff73dcfde59098bef606e9613b1aa3f | tar -x -C /tmp/opencode/agenturm-8gr-src-e3-baseline
CARGO_TARGET_DIR=/tmp/opencode/agenturm-8gr-target-e3-baseline \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --release -p agenturm-app --bin agenturm \
  -p agenturm-plugin-host --bin agenturm-plugin-host --locked
```

| Label | Source commit | Binary | Size | SHA-256 |
| --- | --- | --- | ---: | --- |
| baseline | `9d65937daff73dcfde59098bef606e9613b1aa3f` | `agenturm 0.3.32` release | 32,470,688 B | `7e4e15c5439b7efae8ec812ebb4e5f30b364e88a0e89571c2215c1dba3a093c9` |
| candidate | `b744c61f91d2d710d8725c60701812af5817dfcd` | `agenturm 0.3.32` release | 34,908,248 B | `c898c393c07196e31ae2853259729f25c38fa5132b9bfaef0bb878bdf9c0f638` |

Both builds share the same `agenturm-plugin-host` binary (`16c9eb4dd8c5126ffda519673949f5c3047b3243a3918bc80348199b05645155`). The B8 harness script was read from the candidate worktree (the pinned base predates it); report `metadata.git` therefore shows `b744c61f` for both runs, while `metadata.label` and the binary SHA identify which build was measured. The pinned A1 baseline artifact was consulted for context only; no release resource claim is drawn from it.

### Harness adjustments, disclosed in full

The stock `scripts/usability/decision_load.py` CLI could not produce a comparable candidate run on the stock fixture:

- The stock adapter emits only `usage` observations. With that usage-only history the candidate default decision-first Home rendered only `Capture attention · 18 items · existing review view · 0 show all runs` and had no `› ` selectable row, so `wait_roster` timed out (`--smoke` failure log). Stock baseline `--smoke` succeeds.
- A stock unmodified full run also hit the harness's 163.6 s fixture-seeding timeout while seeding the 1,000,000-observation large fixture on this shared host. Fixture seeding happens entirely before any timed interval.

For the actual matched measurements, a disposable wrapper executed the unmodified `decision_load.py` scenario functions, sampling, report schema and gate evaluator with two disclosed adjustments:

1. **Fixture seed timeout only:** raised to 1200 s (no timed parameter changed). Observed seed times were `3.703 s` (small) and `340.532 s` (large).
2. **Decision-bearing synthetic adapter:** the last `sessions` events of each source (one lifecycle `state: "running"` event per synthetic session, placed at the end so it remains inside the candidate's 500-observation per-session page window) were emitted as `lifecycle` instead of `usage`. Total observation counts, session/source counts, seed, protocol, scenario parameters, cache classes, sampling and report schema are unchanged. Both baseline and candidate ran identical cloned fixtures for both sizes.

| Workload | Requested/retained | Sessions | Sources | Fixture digest | DB bytes |
| --- | ---: | ---: | ---: | --- | ---: |
| small | 20,000 / 20,000 | 200 | 4 | `b60916a0ef9fa942b334603eeb44e8f532c09391bd6b9bdc2da46ff8dc7ccd40` | 14,540,800 |
| large | 1,000,000 / 1,000,000 | 400 | 16 | `73e802e49cb0038d9b6aa6f094253bd0ef4e1ed29570d9a2034a62e04dde6068` | 705,556,480 |

Scenario parameters were the harness defaults: `80x24`, seed `35035`, `5` cold runs, `20` warm runs after `1` warmup, `40` Down/Up scroll keys, `2.0 s` scroll window, `5.0 s` idle window, `0.25 s` resource sampling, `100 ms` collector interval, `80/s` ingestion target, `60 s` timeout. Cold evicts only synthetic history DB/WAL/SHM with `posix_fadvise(POSIX_FADV_DONTNEED)`; executables, shared libraries and filesystem metadata remain warm (this is not root `drop_caches`).

Small and large chunks were run separately against fresh clones of the matched fixtures, with paired baseline/candidate order. The shared host ran other build/test jobs concurrently; the one-minute load average recorded at the end of each chunk was `3.43` (baseline small), `3.52` (candidate small), `7.16` (baseline large), `5.08` (candidate large). Raw JSON reports include raw samples, MAD and deterministic 90% bootstrap CIs for p95; generated measurements are retained outside the repository and are not committed. PTY timings measure decoded terminal cell changes, not terminal-emulator presentation latency; UI paint counters are decoded PTY changes, not internal UI refresh counters.

## Startup and RSS

Gate evaluation uses warm p95 (`startup_warm_p95_ms`, `rss_peak_warm_p95_bytes`) and cold median (`startup_cold_p50_ms`, `rss_peak_cold_p50_bytes`), each allowed at most a 10% regression versus the comparable baseline. All eight fail.

| Workload / cache | Metric | Baseline | Candidate | Delta | Gate |
| --- | --- | ---: | ---: | ---: | --- |
| small / cold | first selectable roster p50 | 15.56 ms | 207.53 ms | **+1233.5%** | **FAIL** |
| small / cold | first selectable roster p95 | 27.87 ms | 208.33 ms | +647.5% | observation |
| small / cold | RSS peak p50 (VmHWM) | 15.49 MiB | 23.23 MiB | **+50.0%** | **FAIL** |
| small / cold | RSS peak p95 | 15.64 MiB | 23.27 MiB | +48.8% | observation |
| small / cold | logical read p50 | 0.35 MiB | 16.04 MiB | +4500.7% | observation |
| small / warm | first selectable roster p50 | 15.03 ms | 126.55 ms | +741.8% | observation |
| small / warm | first selectable roster p95 | 15.38 ms | 129.10 ms | **+739.5%** | **FAIL** |
| small / warm | RSS peak p50 | 15.68 MiB | 23.12 MiB | +47.5% | observation |
| small / warm | RSS peak p95 | 15.92 MiB | 23.39 MiB | **+46.9%** | **FAIL** |
| small / warm | logical read p50 | 0.37 MiB | 16.04 MiB | +4256.6% | observation |
| large / cold | first selectable roster p50 | 21.75 ms | 1739.36 ms | **+7896.7%** | **FAIL** |
| large / cold | first selectable roster p95 | 26.68 ms | 3099.61 ms | +11518.2% | observation |
| large / cold | RSS peak p50 | 14.18 MiB | 39.32 MiB | **+177.3%** | **FAIL** |
| large / cold | RSS peak p95 | 14.37 MiB | 39.47 MiB | +174.7% | observation |
| large / cold | logical read p50 | 0.24 MiB | 79.25 MiB | +33596.7% | observation |
| large / cold | physical read p50 | 0.26 MiB | 45.85 MiB | +17417.9% | observation |
| large / warm | first selectable roster p50 | 16.86 ms | 209.39 ms | +1141.7% | observation |
| large / warm | first selectable roster p95 | 23.90 ms | 372.49 ms | **+1458.8%** | **FAIL** |
| large / warm | RSS peak p50 | 16.89 MiB | 39.46 MiB | +133.6% | observation |
| large / warm | RSS peak p95 | 17.37 MiB | 39.83 MiB | **+129.3%** | **FAIL** |
| large / warm | logical read p50 | 0.68 MiB | 79.23 MiB | +7605.5% | observation |

Warm p95 bootstrap 90% CIs: small baseline `[15.24, 15.85] ms`, candidate `[127.43, 129.31] ms`; large baseline `[18.95, 26.79] ms`, candidate `[210.15, 374.72] ms`. Candidate startup CPU at roster rose from ~`0.00–0.01 s` to `0.05–0.07 s` (small) and `0.18–0.46 s` (large). Candidate open FDs were `13` versus baseline `13` warm / `11` cold large (small cold candidate `13` vs baseline `13`); no FD leak was observed.

## Scroll responsiveness, refresh counts, and pressure

All scroll gates pass, including paused collector isolation. Latency is key-to-paint from PTY key write to decoded selected-row change.

| Workload / scenario | Baseline p50 / p95 | Candidate p50 / p95 | Candidate p95 90% CI | n | Gate |
| --- | ---: | ---: | --- | ---: | --- |
| small / scroll ingest | 2.41 / 2.46 ms | 6.20 / 12.44 ms | [7.27, 12.99] ms | 40 | **PASS** |
| small / scroll paused | 2.45 / 2.85 ms | 2.79 / 2.99 ms | [2.93, 3.31] ms | 40 | **PASS** |
| large / scroll ingest | 6.52 / 12.58 ms | 2.46 / 3.22 ms | [2.62, 4.71] ms | 40 | **PASS** |
| large / scroll paused | 6.21 / 9.92 ms | 2.32 / 2.58 ms | [2.54, 3.09] ms | 40 | **PASS** |

The large baseline scroll tails were noisier on the shared host; both remain far below the 100 ms gate. Paused checks passed on all four runs (`collector_process_state: T`, `collector_refresh_cycles_delta: 0`, collector CPU delta `0.0 s`).

| Workload / scenario | Collector cycles | Obs delta (of 160 appended) | UI paint events | Cockpit CPU / RSS | Collector CPU / logical read | Cockpit wakeups/s |
| --- | ---: | ---: | ---: | --- | --- | ---: |
| small ingest, baseline | 18 | 160 | 63 | 8.37% / 16.33 MiB | 8.84% / 61.1 MiB/s | 40.45 |
| small ingest, candidate | 17 | 160 | 40 | 12.09% / 25.82 MiB | 14.42% / 57.8 MiB/s | 66.03 |
| small paused, baseline | 0 | 0 | 40 | 1.50% / 16.42 MiB | 0.00% / 0 | 31.00 |
| small paused, candidate | 0 | 0 | 40 | 1.50% / 23.29 MiB | 0.00% / 0 | 30.50 |
| large ingest, baseline | 3 | 96 | 49 | 6.51% / 18.52 MiB | 74.40% / 1.06 GiB/s | 46.50 |
| large ingest, candidate | 4 | 120 | 40 | 5.58% / 39.37 MiB | 64.17% / 1.38 GiB/s | 34.41 |
| large paused, baseline | 0 | 0 | 42 | 1.50% / 18.45 MiB | 0.00% / 0 | 52.00 |
| large paused, candidate | 0 | 0 | 40 | 2.50% / 39.80 MiB | 0.00% / 0 (cockpit read 60 B/s) | 32.99 |

Ingestion achieved `80.0/s` in both builds (160 events appended over 2 s on one configured source). Candidate UI paint events under ingestion/scroll are exactly the 40 key changes; baseline paints extra background roster updates (63/49). Large collector pressure dominates the ingestion window for both builds: `64–74%` of one CPU core and `~1.0–1.4 GiB/s` logical reads, with candidate collector wakeups in that window at `2011/s` versus baseline `215/s` on large (small `162.7/s` vs `110.7/s`). Cockpit p95 still passes at `3.22 ms`; this is a reported pressure observation, not a new failed threshold. Observations delta is commit subsetting within the measured window, not lost events (`events_appended` was 160 for both).

## Idle cost

| Workload / process | Metric | Baseline | Candidate |
| --- | --- | ---: | ---: |
| small / idle archive | CPU | 0.0% | 0.4% |
| small / idle archive | RSS peak / median | 16.43 / 16.42 MiB | 25.04 / 22.75 MiB |
| small / idle archive | logical read per s | 0.0 B/s | 211,369 B/s |
| small / idle archive | decoded paints / PTY bytes | 2 / 271 B | 0 / 42 B |
| small / idle archive | open FDs delta | 0 | +2 |
| large / idle archive | CPU | 0.2% | 0.6% |
| large / idle archive | RSS peak / median | 18.73 / 18.73 MiB | 39.53 / 34.85 MiB |
| large / idle archive | logical read per s | 1,638 B/s | 572,628 B/s |
| large / idle archive | decoded paints / PTY bytes | 2 / 271 B | 0 / 56 B |
| large / idle archive | open FDs delta | 0 | +2 |
| small / idle collector | cycles / per s | 50 / 10.0 | 48 / 9.6 |
| small / idle collector | CPU | 0.4% | 0.8% |
| small / idle collector | RSS peak / median | 11.43 / 11.31 MiB | 11.68 / 11.54 MiB |
| small / idle collector | logical read / write per s | 4,080 / 15,479 B/s | 3,915 / 14,853 B/s |
| small / idle collector | wakeups per s | 79.59 | 84.36 |
| large / idle collector | cycles / per s | 47 / 9.4 | 46 / 9.2 |
| large / idle collector | CPU | 1.8% | 2.2% |
| large / idle collector | RSS peak / median | 12.32 / 12.12 MiB | 11.79 / 11.67 MiB |
| large / idle collector | logical read / write per s | 15,488 / 53,880 B/s | 15,161 / 52,741 B/s |
| large / idle collector | wakeups per s | 269.15 | 183.99 |

No process exceeded `leak_ok` thresholds (FDS end <= start + 2). Physical IO per second was unavailable on this host for idle windows (`/proc/<pid>/io` physical counters returned null); logical `rchar/wchar` deltas are reported. `idle_collector` threads peak at 17 for large and 5 for small, matching configured source count plus host threads.

## Input-thread probe

Baseline and candidate small-workload probes both completed (`available: true`, `status: ok`, strace `-ff -ttt -yy` on the main thread; probe window `0.333 s` / `0.331 s`, 12 scroll keys). Counts: fixture history reads `0`, fixture source reads `0`, fixture other reads `0`, other file reads `0`, terminal/IPC reads `12`, **non-terminal reads `0`** for both. Threshold is `0`; **PASS**. The harness probes only the first workload (small) by design.

## Investigation: refresh storms, per-owner reads, stale work, and pressure

### 1. Startup read amplification and RSS blocker (failing gate)

The candidate made decision-first Home the default startup path (`crates/applications/agenturm-app/src/lib.rs:2301`, `decision_home: true`; initial request at `crates/applications/agenturm-ui/src/workspace.rs:7016`, `:7062`, `:7079`). The initial `WorkspaceRequest::DecisionHome` response is built synchronously in the reader lane by `load_decision_page` (`crates/applications/agenturm-app/src/lib.rs:2462-2478`, `crates/applications/agenturm-app/src/decision_page.rs:427`), followed by review/visit projections before any row is painted.

`load_decision_page` reads up to `MAX_INBOX_SESSIONS = 24` sessions and, for each session, calls `read_session_observations` with `INBOX_OBSERVATION_LIMIT = 500` in a sequential loop (`crates/applications/agenturm-app/src/evidence_inbox_page.rs:61-62`; `crates/applications/agenturm-app/src/decision_page.rs:439-505`, `:1270-1289`, `:1298-1316`). That is up to 24 bounded per-session observation queries (up to 12,000 observation rows) plus enrichment (`enrich_session_catalog` at `decision_page.rs:482`) before the first selectable row. Measured effect: startup logical reads `0.35 -> 16.04 MiB` (small) and `0.24 -> 79.25 MiB` (large), cold physical reads `0.26 -> 45.85 MiB` (large), warm p95 latency `15.38 -> 129.10 ms` (small) and `23.90 -> 372.49 ms` (large), and RSS peak `15.92 -> 23.39 MiB` (small) and `17.37 -> 39.83 MiB` (large). The pinned baseline's default Agents Home publishes the basic roster preview first via the progressive roster path (`crates/applications/agenturm-app/src/lib.rs:2218-2241`, `:2576`), so its first selectable row is not gated on these observation reads.

**Blocker:** default startup path `workspace.rs:7079` -> `lib.rs:2462` -> `decision_page.rs:427` is over the pre-registered 10% startup/RSS gate on every comparable metric. **Required resolution:** restore progressive first-row rendering (publish basic decision rows before observation enrichment/details) and/or replace the 24 sequential per-session observation reads with a bounded summary/index projection or lazy per-owner read; keep startup and RSS within 10% of the comparable baseline, or record a validated exception — no exception exists today.

### 2. Per-owner / per-session read path

The decision page bounds the page at 24 sessions and 500 observations per session, but expands rows into up to 128 exact owners in memory (`crates/applications/agenturm-app/src/decision_page.rs:96` `MAX_INBOX_OWNERS`, loop around `:560-602`) and re-filters the session observations per owner (`refs_owned` filter). The expensive database work is per session, not per owner, and repeats on every refresh request; owner expansion itself does in-memory filtering over the same observation slice. With the measured `16.04 MiB` / `79.25 MiB` logical reads per startup, this path is the primary per-owner/per-session read cost to bound alongside startup.

### 3. Background roster refresh storm and stale Decision Home (outstanding blocker)

The history watcher polls `PRAGMA data_version` every 250 ms and raises `RosterWakeSignal` on every committed change (`crates/applications/agenturm-app/src/history_change_watch.rs:9-37`). `refresh_roster_if_due` runs on every frame while decision-first Home is active after its initial request resolves: its guard excludes only `browsing_requests`, `inbox_state`, and pending changes, not an active `decision_home` (`crates/applications/agenturm-ui/src/workspace.rs:1539-1560`, `roster_active` at `:1596-1605`). On wake it requests a full `Sessions(None)` roster load (`workspace.rs:1567-1572`), and its result is applied only to `self.agents` in `finish_refresh` (`workspace.rs:1831-1880`), never to the decision-first Home state. Meanwhile `DecisionHome` itself is replaced only by explicit `R`/navigation requests (`workspace.rs:3948-3957`).

Consequences measured here:

- **Hidden work while idle/paused:** candidate archive idle logical reads were `211,369 B/s` (small) and `572,628 B/s` (large) over the 5 s window (~1.06 MiB / 2.86 MiB) versus `0` / `1,638 B/s` baseline; CPU `0.4%` / `0.6%` versus `0.0%` / `0.2%`. Large paused-collector cockpit logical reads were `1,429,338 B/s` over the 2 s window (~2.86 MiB) versus `60 B/s` baseline. This is consistent with a periodic full roster refresh while Decision Home is displayed and gains nothing for the visible decision rows.
- **Under ingestion:** candidate small scroll-ingest cockpit wakeups rose to `66.03/s` vs `40.45/s` baseline and cockpit CPU to `12.09%` vs `8.37%` (collector CPU also `14.42%` vs `8.84%`); candidate UI paints stayed at the 40 key changes while baseline painted 63/49 including background roster updates. On large, candidate wakeups were lower (`34.41/s` vs `46.50/s`) amid high host load, but background roster reloads still occur on every wake path.
- **Stale view:** because `finish_refresh` never updates decision Home and `DecisionHome` has no wake-triggered refresh, live ingestion does not refresh the displayed decision rows until the operator presses `R` (`workspace.rs:3948-3957`). The off-thread coalescing/generation-fencing `DecisionLoader` exists (`crates/applications/agenturm-app/src/decision_loader.rs:492-618`) but is still marked `#![allow(dead_code)]` (`:20`) and has no callers outside its module.

**Blocker:** `workspace.rs:1539-1572` + `:1831-1880` + `:3948-3957`. **Required resolution:** suppress roster/Agents refreshes while decision-first Home is the active view, or route the coalesced roster wake into a generation-fenced Decision Home refresh so displayed rows are not stale; wire or remove the unused `DecisionLoader`. Proposed gate: zero hidden roster-load IO while Decision Home is idle, and a visible Decision Home refresh after a committed ingestion change without requiring manual `R`.

### 4. Pressure and side effects

- Collector pressure under large ingestion is high for both builds (`64–74%` CPU, `~1.0–1.4 GiB/s` logical reads, 16 sources); the candidate build does not introduce this pressure, and cockpit key-to-paint remains `3.22 ms` p95. The large candidate collector wakeup spike (`2011/s` vs `215/s`) needs follow-up in the collector path if it reproduces.
- The candidate opens `DecisionVisits` / bookmark state during each Home load (`crates/applications/agenturm-app/src/decision_page.rs:1203-1225`, backed by `decision_visits.rs:436-462` and acknowledgement at `:679`); first-visit state may write the durable journal. Idle and paused candidate windows showed `+2` open FDs versus baseline (`leak_ok` still true) and `Decision Home` always reports `refresh_pending: false` (`decision_page.rs:892`). This side effect is small compared with startup/RSS but should be checked when the load path is reduced.
- The stock usage-only fixture incompatibility itself is a harness/product boundary: the decision Home hides collection-attention-only history behind a banner with no selectable row. That is a precise blocker for bringing B8 stock `decision_load.py` to candidate parity: either emit decision-bearing synthetic events (as measured here) or make collection-attention items reachable/selectable; otherwise stock B8 `wait_roster` cannot measure candidate Home.

## Proposed gates and outstanding status

Pre-registered B8 gates are unchanged and remain authoritative:

1. `p95_key_to_paint_ms < 100` under ingestion and paused collector — **MET** on small/large (candidate max `12.44 ms`).
2. `no_input_thread_reads == 0` — **MET** on the small probe.
3. `startup_rss_regression <= 10%` — **FAIL / OUTSTANDING** (all eight metrics).

Proposed follow-up gates (not yet satisfied or existing thresholds lowered):

| Proposed gate | Threshold | Observed status |
| --- | --- | --- |
| Idle archive responsiveness | cockpit CPU <= 1% of one core; no periodic decoded repaint after settle | Candidate `0.4%` / `0.6%`, `0` paints: **MET**; hidden read IO and `+2` FDs still open blocker. |
| Idle collector cost | no > 1 percentage-point CPU regression and cycles within 10% of 100 ms cadence | Candidate `+0.4 pp` CPU and `9.2–9.6` cycles/s: **MET**. |
| Background work while Decision Home is active | zero roster-load reads while idle or paused; no hidden refresh storm | **FAIL** (`211–573 KB/s` idle archive, `1.43 MB/s` large paused; code path above). |
| Decision Home freshness | committed ingestion change becomes visible without manual `R` | **FAIL** by code path (`finish_refresh` updates only Agents; explicit `R` only). |
| Decision Home startup/RSS | <= 10% versus pinned default launch | **FAIL** (`+46.9–177.3%` RSS, `+739.5–7896.7%` latency). |

Release disposition: **startup/RSS and hidden background refresh/stale decision view are outstanding gates**. The candidate must resolve or explicitly gate the failing paths above before a responsiveness claim is made. No threshold was relaxed and no metric was guessed.

## Limitations

- Synthetic, deterministic metadata histories only; no operator database, prompt, transcript, tool output, native provider, network or live service was read.
- Linux x86-64 only; no native macOS/Windows measurement, no terminal-emulator presentation latency, no human participants or productivity measurement.
- Shared host with concurrent build/test jobs; end-of-chunk 1-minute load averages were `3.43–7.16` on 8 logical CPUs. Raw samples, MAD and deterministic bootstrap 90% CIs are retained in the non-committed raw JSON reports; shared-host noise can widen tails (especially large baseline scroll).
- Cold class evicts history DB/WAL/SHM only with `posix_fadvise`; executable, shared libraries and metadata remain warm; root `drop_caches` was not used. Fixture setup/backfill/checkpointing and seeding are outside timed intervals, though two wrapper adjustments were needed for the stock corpus (seed timeout and decision-bearing lifecycle-at-end adapter, disclosed above).
- Baseline and candidate defaults are different Home products (classic Agents versus decision-first Home) measured under matched workload/counts/seed/settings; this is a default-launch responsiveness comparison, not a same-component microbenchmark. Large and small chunks ran in separate harness invocations against fresh cloned fixtures; host load and generator differ from a single-process run.
- The wrapper changed only fixture seeding timeout and adapter event kinds for measurement; it did not change timing code, sampling, scenario code, gate thresholds, or the report evaluator. Raw generated reports are not committed.
