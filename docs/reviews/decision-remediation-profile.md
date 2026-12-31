# Decision Home remediation profile (FIX-1)

**Date:** 2026-12-30  
**Ticket:** `agenturm-8gr.42` (FIX-1 · Profile decision Home startup, RSS, and archive reads)  
**Ownership:** this report only (`docs/reviews/decision-remediation-profile.md` and `.html`)  
**Candidate:** `488b7a1b2b53bcc8aa1e6b2272e99f18b1780cee`  
**Pinned baseline:** `9d65937daff73dcfde59098bef606e9613b1aa3f`  
**Host:** Linux 7.0.0-44-generic x86-64 · 11th Gen Intel Core i7-1165G7 @ 2.80 GHz (8 logical CPUs, `powersave` governor) · 16,449,536,000 B RAM · rustc/cargo 1.100.0 · Python 3.14.10 for the pyte 0.8.2 wrapper (system Python 3.12.3)  
**Scope:** local, synthetic, read-only saved-history (`cockpit --db`) measurements and profiling. No push, PR, remote, release, Beads write, or source commit other than this report. `scripts/usability/decision_load.py` was not modified (SHA-256 `24e8503d13c098ebc56290056695775c1333846028934e239921355e8fdaef56`, identical to `488b7a1b`).

## Bottom line

The default decision-first Home startup path at `488b7a1b` **reproduces the E3 startup/RSS/archive-read regression** on a matched small decision-bearing fixture. In clean release builds on this host:

- Warm first-selectable p50 is **62.65–128.55 ms** across four batches (baseline **17.01–17.02 ms**, p50 +268% to +655%; p95 130.09–139.25 ms vs 18.23–19.84 ms). The spread is a real UI polling-tick cliff, not just timer jitter: the backend finishes near the workspace's 62 ms polling tick, so it either paints at ~62.5 ms (tick hit) or waits until ~127–143 ms (tick miss).
- Warm RSS peak p50 is **23.30–24.82 MiB** vs baseline **17.51–17.69 MiB** (+32% to +41%); cold RSS p50 is **24.64 MiB** vs **17.14 MiB** (+44%).
- Warm logical reads are **16,815,054 B (16.04 MiB)** vs baseline **0.35–0.70 MiB**; cold physical reads are **3,743,744 B (3.57 MiB)** vs **0.33–0.42 MiB**.
- The candidate still performs **24 per-session observation reads** and **25 extra observation-page queries during enrichment** before returning the full page. On the warmed release profile, the 24 observation reads account for **15,810,560 B of 16,806,188 B archive reads (94.08%)**, **31.795 ms of 78.616 ms backend response time (40.4%)**, and **216 of 618 SQL statements**. Enrichment accounts for another **753,664 B (4.48%)**, **17.69 ms median (22.7%)**, and **216 SQL statements**.
- No first selectable row is published before the full evidence page: internal basic rows exist at **~4.7–5.0 ms** after process entry, but the first painted row is the full evidence row (same frame as useful evidence). Baseline publishes a preview row at median **16.28 ms** and enriched state details at median **39.58 ms** (5-run PTY probe).
- The UI result-poll backoff adds a median **48.27 ms** (range 36.02–57.22 ms) between backend response and paint in the instrumented warm runs, and creates the ~62.5 vs ~127–143 ms clean bimodality.
- A fresh 5 s idle-archive run on the small fixture reproduces E3's hidden background read path exactly on the candidate: **1,056,868 logical bytes over 5 s (211,369.8 B/s)**, **114,688 physical bytes**, **+2 open FDs**, 0 decoded paints, CPU 0.6%, vs baseline **0 B**, 0 FD delta.

These are framing/blocker measurements before FIX-2/FIX-3/FIX-4 work. No threshold was changed and no release claim is made.

## Exact builds and binaries

Release builds used separate external target directories (never an existing checkout target):

```sh
# Candidate 488b7a1b (worktree)
cd /home/abhishekash/abhi-codes/agentic/agenturm-decision-home/workers/wt-fix-42-profile
CARGO_TARGET_DIR=/tmp/opencode/decision-fix-profile-target \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --release -p agenturm-app --bin agenturm \
  -p agenturm-plugin-host --bin agenturm-plugin-host --locked

# Baseline 9d65937d (disposable git archive extraction)
mkdir -p /tmp/opencode/decision-fix-profile-baseline-src
git archive 9d65937daff73dcfde59098bef606e9613b1aa3f | \
  tar -x -C /tmp/opencode/decision-fix-profile-baseline-src
cd /tmp/opencode/decision-fix-profile-baseline-src
CARGO_TARGET_DIR=/tmp/opencode/decision-fix-profile-target-baseline \
  bash /home/abhishekash/abhi-codes/agentic/agenturm-tools/run-cargo.sh \
  cargo build --release -p agenturm-app --bin agenturm \
  -p agenturm-plugin-host --bin agenturm-plugin-host --locked
```

| Build | Source | Profile | Size (B) | SHA-256 |
| --- | --- | --- | ---: | --- |
| baseline `agenturm` | `9d65937d` | release | 32,470,688 | `7e4e15c5439b7efae8ec812ebb4e5f30b364e88a0e89571c2215c1dba3a093c9` |
| candidate `agenturm` | `488b7a1b` | release | 34,908,592 | `3dcc775e40ca22726ff1d5ffb6f7b7c96bef2cb0abddaf91809b9f960f8e02ea` |
| instrumented candidate | `488b7a1b` + temp counters (reverted) | release | 34,686,888 | `75e78e68173b8adf4f6647f29a9916221dc2e92b1eccb00c33e7b6135c17f58b` |
| `agenturm-plugin-host` | both builds | release | 891,064 | `16c9eb4dd8c5126ffda519673949f5c3047b3243a3918bc80348199b05645155` |
| debug candidate | `488b7a1b` code line, existing F1 integration debug build | debug | 374,611,208 | `9f513831fd74dac40edb618945933d787b59df27c74e3c62902f5150af9c46fc` |

Both release binaries report `agenturm 0.3.32` and share the identical release `agenturm-plugin-host` hash (also identical to E3's plugin-host hash). The debug binary was **not** rebuilt by this ticket; it is the pre-existing `/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm` from the F1 integration line (product code at `c0471b57`/`488b7a1b`; only F1 docs changed after the product tests), and is reported separately below as debug evidence only.

## Fixture and harness (unmodified script + disclosed wrapper)

The committed `scripts/usability/decision_load.py` cannot produce a decision-bearing small fixture for the candidate on its stock adapter: stock events are `usage` only and candidate decision Home shows no selectable row (`wait_roster` times out). E3's disposable wrapper was not present under `/tmp/opencode/e3_*`; only the two raw E3 JSON reports were present. Therefore this profile used a **reconstructed** disposable wrapper around the unmodified `decision_load.py` module (`/tmp/opencode/fix42_harness.py`):

- It imports the committed script read-only and replaces only the generated synthetic adapter's event kinds for the **last `sessions` observations per source** (one lifecycle `state: "running"` event per synthetic session at the end of the stream, inside the candidate's 500-observation page window), matching E3's disclosed adapter behavior. All timing, sampling, scenario, report and gate code is the committed code.
- It seeds one small workload and clones the SQLite file for each binary/batch so both builds read the identical database.
- No 1,000,000-observation fixture was seeded; large-workload numbers below are explicitly labeled E3 raw-report context (`b744c61f`).

Exact seed command:

```sh
/tmp/opencode/pyte-venv/bin/python -B /tmp/opencode/fix42_harness.py seed \
  --binary /tmp/opencode/decision-fix-profile-target-baseline/release/agenturm \
  --plugin-host-dir /tmp/opencode/decision-fix-profile-target-baseline/release \
  --out /tmp/opencode/fix42-profile
```

Fixture definition and manifest (`/tmp/opencode/fix42-profile/seed.json`):

| Field | Value |
| --- | --- |
| Workload | small: 20,000 observations, 200 sessions, 4 configured sources, seed 35035 |
| Observations retained / distinct events / sessions / sources | 20,000 / 20,000 / 200 / 4 |
| DB size | 14,540,800 B |
| Seed time / collector cycles / exit | 2.957 s / 20 / 0 |
| Adapter SHA-256 | `61a9ec6149e8dd9746cee69e7da2758073073046412dd601735c31afbeba1dc5` |
| Fixture digest (harness formula) | `6490319e3583ab7ec9a336a9f614c414abcb9bb74777bf7ada1f148634afd9a6` |

**Digest difference disclosed:** this fixture digest differs from E3's small digest `b60916a0...` because E3's wrapper source/adapter SHA (`b6f9cf63...`) was unavailable; the reconstructed adapter produces the same counts, DB byte size (14,540,800 B), session/source layout and lifecycle-at-end pattern, and is matched byte-for-byte between baseline and candidate here. It is not claimed to be identical to E3's digest.

Scenario runner (unmodified `decision_load.run_start_scenario`, called through a disposable wrapper):

```sh
/tmp/opencode/pyte-venv/bin/python -B /tmp/opencode/fix42_start_bench.py \
  --binary <agenturm> --label <label> --mode warm --runs 20 \
  --run-dir /tmp/opencode/fix42-profile/<dir> --out /tmp/opencode/fix42-<label>.json
```

Warm default: 80×24 PTY, 1 warmup + 20 measured launches; cold: 5 launches with `posix_fadvise(POSIX_FADV_DONTNEED)` on the history DB/WAL/SHM before each launch (not root `drop_caches`). PTY first-selectable timing is wall time from spawn to first decoded `›` row. RSS peak is VmHWM; logical/physical IO are `/proc/<pid>/io` `rchar`/`read_bytes` deltas.

## Clean release reproduction (small fixture)

All host batches ran on a shared host; end-of-batch 1-minute load averages are shown. The CPU governor was `powersave`; candidate warm p50 flipped between ~128 ms and ~63 ms across batches because the backend landed on opposite sides of the workspace's polling schedule.

| Batch | n | first-selectable p50 (ms) | p95 (ms) | min–max (ms) | RSS peak p50 / p95 (MiB) | logical reads p50 (B) | physical p50 (B) | CPU p50 (s) | loadavg 1m at end |
| --- | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| baseline warm #1 | 20 | 17.008 | 18.234 | 14.950–23.743 | 17.51 / 18.11 | 492,481 | 0 | 0.00 | 3.42 |
| baseline warm #2 | 20 | 17.025 | 19.844 | 14.743–22.478 | 17.69 / 18.05 | 701,377 | 0 | 0.00 | 3.24 |
| baseline cold #2 | 5 | 16.635 | 17.327 | 15.453–17.327 | 17.14 / 17.61 | 377,793 | 348,160 | 0.00 | 3.26 |
| candidate warm #1 | 20 | 127.815 | 131.224 | 126.756–131.267 | 24.72 / 25.08 | 16,815,054 | 0 | 0.055 | 3.40 |
| candidate warm #2 | 20 | 128.547 | 130.087 | 65.390–132.296 | 24.82 / 25.11 | 16,815,054 | 0 | 0.050 | 3.26 |
| candidate warm #3 | 20 | 62.650 | 139.253 | 62.182–143.052 | 23.30 / 23.55 | 16,814,998 | 0 | 0.050 | 5.57 |
| candidate warm #4 | 10 | 63.556 | 139.062 | 62.289–139.062 | 24.23 / 24.66 | 16,814,998 | 0 | 0.050 | 4.28 |
| candidate cold | 5 | 129.611 | 208.679 | 127.974–208.679 | 24.64 / 24.88 | 16,815,054 | 3,743,744 | 0.060 | 3.26 |

Notes:

- Baseline logical-read samples vary from 345k to 857k B depending on where the process snapshot lands relative to the progressive preview and background enrichment/refresh (the snapshot is taken when the preview row is visible). E3's historical baseline small warm p50 was 385,965 B with 15.03 ms p50; the same binary hash reproduced 17.0 ms p50 and 0.49–0.70 MiB p50 here on a busier host. Candidate logical reads are stable at 16,815,054 B across all warm runs.
- Candidate warm p50 `62.65–128.55 ms` (vs baseline 17.0 ms) is +268% to +655%; p95 `130.09–139.25 ms` (vs baseline 18.23–19.84 ms) is +556% to +664%. Every batch fails the pre-registered <=10% startup/RSS gate by a wide margin, consistent with E3.
- Candidate cold p50 129.61 ms (p95 208.68 ms) vs baseline 16.64/17.33 ms; E3's earlier cold run had candidate p50 207.53 ms. Cold variance on this host (and freezes from other jobs) is high; the candidate's 3.57 MiB physical read is reproducible.
- Warm RSS increase vs baseline is +32% to +41% p50 and +30% to +39% p95. Instrumented probe VmHWM median was 25,669,632 B = 24.48 MiB, consistent with the clean batch range.

## First-row vs useful-evidence timing

The harness's "first selectable roster" is defined as the first decoded PTY frame containing a selected `›` row. It is **not** the same as decision evidence:

- **Baseline (classic Agents Home, progressive roster):** three frames are painted. Frame 1 is loading (~7–15 ms). Frame 2 is a selectable preview row with no recorded state (`—`) at median **16.277 ms** (5 PTY-probe runs: 14.347–25.574 ms); footer says `Loading run states and task details…`. Frame 3 is the **enriched/useful state** row (`● Working`, populated state column and footer) at median **39.577 ms** (range 38.822–81.677 ms). The probe snapshot taken after the 0.4 s settle read 1,102,785 B; the canonical first-selectable resource snapshot in the harness table above is taken at row arrival.
- **Candidate (decision-first Home):** only two frames are painted: loading at ~6.5–8 ms (`Loading decision home…`) and the complete evidence row at the first selectable frame. The first selectable row already includes decision reason/action evidence (`The run is recorded as working. Enter Review the work`). There is **no earlier selectable first-row paint**: first-row time == useful-evidence time. Clean probe runs painted this frame at **62.524 ms** median (62.201–63.559 ms, n=3); an earlier clean probe at a slower CPU state painted at 127.714 ms, and the harness batches cover 62.65–128.55 ms p50. For comparison, E3's candidate warm p50 was 126.55 ms.
- **Internal candidate timestamps (instrumented warm, 7 runs):** basic catalog rows exist internally at median **~5.0 ms** after process entry (`setup 3.10 + session query 1.63 + basic catalog 0.27`; representative run 4.669 ms), but the app does not publish them. The full evidence model is built at median ~70 ms after process entry and the reader response is built at median **78.646 ms** (range 70.496–93.836 ms; instrumentation adds overhead, see below); PTY first-selectable/useful frame follows after the UI poll wait. The ~5 ms → ~63–128 ms gap is the cost of withholding basic rows until full evidence assembly plus UI polling.
- **UI polling cliff:** workspace polls the result channel with `result_poll` starting at 8 ms after the first draw and doubling (8 → 16 → 32 → 64 ms, capped at idle 80 ms) (`workspace.rs:7205`, `workspace.rs:7316-7318`, `next_poll_wait` at `workspace.rs:6824-6837`; result receive at `workspace.rs:7146`). Observed poll intervals mean the result is checked around ~14, ~30, ~62 and ~126 ms after process start. Backend completion near 56–62 ms produces the clean 62.5 ms mode; completion just after the ~62 ms tick produces the 127–143 ms mode. In the instrumented warm runs, `response_built` → final PTY frame gap median was **48.27 ms** (range 36.02–57.22 ms).

## Candidate phase attribution (release + temporary instrumentation)

Temporary instrumentation was added to the worktree, built in release profile, measured, and then fully reverted before commit. It consisted of: a counting global allocator (Rust allocator calls/bytes/live/peak), phase marks reading `/proc/self/io` + `/proc/self/status` + allocator counters, and a temporary SQLite `sqlite3_profile` callback on read-only `Store` connections aggregating SQL statement count/time. Caveats: the global allocator counts **Rust allocations only** (SQLite's C heap, shared mappings, stacks and page cache are outside it); SQLite profile times are quantized to ~1 ms on this host and are used only as a rough total, while query counts are exact; mark reads/log writes add ~43 KB logical `rchar` and ~10–20 ms CPU/wall overhead relative to clean release. Phase shares are from the instrumented run, not the clean benchmark; clean PTY/RSS/read numbers are in the tables above.

Representative warm run (closest to the 7-run median backend response; 7-run median `decision_response_built` elapsed since init is 78.646 ms, range 70.496–93.836 ms; this run is 78.616 ms since `cockpit_enter`). Archive bytes are from a separate `strace -ff -ttt -yy -T -e trace=read,pread64,openat,close` run aligned to the same phase mark wall times; total history-file reads 16,806,188 B, matching phase `/proc/io` deltas. SQL counts are exact per warm run (618 statements); allocation columns are the representative run (7-run totals: median 139,794 allocation calls, 29,517,633 B cumulative requested bytes; final live 949,675 B; peak live 5,074,302 B).

| Phase (candidate) | Rep. ms | % of 78.616 ms | 7-run median ms (range) | Archive read B (`strace`) | % archive reads | SQL stmts | Rust alloc calls | Rust alloc bytes |
| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| Process/ext/store/request setup | 2.862 | 3.6% | 3.103 (2.639–3.671) | 90,412 | 0.54% | 98 | 1,916 | 880,936 |
| Session page query (24 rows) | 1.566 | 2.0% | 1.633 (1.078–1.811) | 147,456 | 0.88% | 86 | 535 | 558,889 |
| Basic catalog rows (internal only) | 0.241 | 0.3% | 0.267 (0.172–0.287) | 0 | 0.00% | 2 | 286 | 215,754 |
| Enrichment (titles/pending/review ledger) | 23.263 | 29.6% | 17.690 (15.242–23.861) | 753,664 | 4.48% | 216 | 8,356 | 3,129,731 |
| 24 per-session observation reads | 31.795 | 40.4% | 31.795 (31.245–46.430) | 15,810,560 | 94.08% | 216 | 16,073 | 7,799,710 |
| Owner projection (up to 128 owners) | 4.661 | 5.9% | 4.924 (4.661–7.338) | 0 | 0.00% | 0 | 41,304 | 9,072,613 |
| Coverage inputs | 0.083 | 0.1% | 0.092 (0.063–0.153) | 0 | 0.00% | 0 | 40 | 7,685 |
| Pre-reduction (quality/health/change) | 4.025 | 5.1% | 4.177 (4.025–5.783) | 0 | 0.00% | 0 | 18,992 | 1,326,361 |
| Evidence reductions (verdict/incident) | 7.899 | 10.0% | 8.830 (7.899–9.497) | 0 | 0.00% | 0 | 38,106 | 4,750,293 |
| Model build (details/ranked) | 0.600 | 0.8% | 0.542 (0.515–0.600) | 0 | 0.00% | 0 | 5,857 | 721,528 |
| Load return | 0.754 | 1.0% | 0.754 (0.715–1.010) | 0 | 0.00% | 0 | 6 | 5,245 |
| Response: input | 0.224 | 0.3% | 0.229 (0.216–0.292) | 0 | 0.00% | 0 | 3,043 | 264,857 |
| Response: reviews | 0.323 | 0.4% | 0.339 (0.323–0.400) | 0 | 0.00% | 0 | 4,190 | 521,834 |
| Response: visits | 0.221 | 0.3% | 0.183 (0.179–0.267) | 0 | 0.00% | 0 | 911 | 230,686 |
| Response build | 0.038 | 0.0% | 0.041 (0.035–0.064) | 0 | 0.00% | 0 | 150 | 15,352 |
| **Total (backend response)** | **78.616** | **100%** | **78.646 (70.496–93.836)** | **16,806,188** | **100%** | **618** | **139,765 + mark overhead** | **29,501,474 + mark overhead** |

Notes and attribution:

- **Archive reads dominate in the observation phase, not enrichment:** 15,810,560 B across 24 `read_session_observations` calls = **658,773 B per session** on average; all reads are `pread64`/`read` on the main `history.sqlite` fd in the strace run (no sidecar/WAL read bytes observed during warm startup). The enrichment phase (which contains 25 observation-page SELECTs) reads 753,664 B = 30,147 B per enrichment observation-page query on average; the 24 decision observation-page SELECTs read 15.81 MB = 95.5% of the 16.56 MB read across the two observation-reading phases (94.08% of total archive bytes).
- **SQL statement count is inflated by repeated metadata wrappers:** 618 statements per startup = 98 schema-validation statements (49 on each of the two read-only `Store` connections opened before the first row), 86 session-page statements, 2 basic-catalog statements, 216 enrichment statements, 216 observation statements. Across one run the 618 statements include **132 `PRAGMA user_version`**, **72 session lifecycle/fact SELECTs**, **56 history-identity lookups**, **53 `BEGIN DEFERRED`**, **52 `sql` schema lookups**, **51 retention-state reads**, **51 max-sequence/watermark reads**, **50 `ROLLBACK`**, **49 observation-page SELECTs**, **22 `PRAGMA table_info`**, plus 30 smaller schema/index/transaction/request-index/attention/catalog statements. Only 49 of the 618 statements are observation-page reads. SQLite profile total was quantized at ~15–31 ms across runs, so statement-time shares are not claimed; phase wall time is the attribution basis.
- **Enrichment does 25 observation-page reads of its own** (`session_titles::load`, `roster_activity`, `native_session_context` path called from `enrich_session_catalog`, `lib.rs:2924-2928`) before the explicit decision observation loop; together with the 24 decision reads there are 49 observation-page SELECTs per startup. That is why enrichment is 22.7% of median backend time even though it is only 4.48% of archive bytes.
- **Allocation concentration is downstream of reads:** owner projection is only 4.9 ms (6.5% time) but performs **41,304 allocation calls / 9.07 MB requested (29.6% of calls, 30.8% of bytes)**; evidence reductions perform 38,106 calls / 4.75 MB (27.3% calls, 16.1% bytes); pre-reduction 18,992 calls / 1.33 MB (13.6% calls); observations 16,073 calls / 7.80 MB (11.5% calls, 26.4% bytes). Peak Rust live heap is 4.84 MiB; RSS VmHWM is ~24.48 MiB, so most RSS is outside the Rust heap counter (SQLite C heap/mappings/stacks/allocator overhead).
- **Response sidecars are small on this fixture:** input + reviews + visits + response build total ~0.81 ms (about 1% of backend) and no archive-byte reads; `decision_visits_built` was 0.22 ms (0.3%). They should still stay off the first-row path when progressive summary publishes, but they are not the startup bottleneck here.
- **Cold instrumented runs (3)** were noisy: backend response median 176.8 ms (range 103.0–614.5 ms), dominated by the observation phase (median 97.4 ms, range 61.5–513.9 ms) with the same archive-byte attribution; clean cold p50/p95 are in the table above. Do not use the single worst cold outlier as a central estimate.

## Query-level archive-read attribution

| Query group | Per warm startup | Archive read bytes (phase attribution) | Notes |
| --- | ---: | ---: | --- |
| Store open schema validation (2 connections) | 98 SQL (49 + 49) | 82,120 B (41,060 × 2) | `Store::open_read_only` validation; one archive open + one foreground reader-lane open |
| Startup open (`prepare_cockpit_store` path) | 0 profiled SQL | 8,292 B | `lane_startup_open` |
| Session page query (`query_roster_sessions` 24 rows) | 86 SQL | 147,456 B | 1 session page SELECT + 72 lifecycle/fact SELECTs + 4 source-gap + metadata |
| Basic catalog (`basic_session_catalog`) | 2 SQL | 0 B | `history_identity` only; rows are ready internally at ~5 ms but not painted |
| Enrichment (`enrich_session_catalog`) | 216 SQL | 753,664 B | 25 observation-page SELECTs + 55 user_version + 29 identity + 26 each retention/max-seq/begin/rollback + 2 request index + attention + commit |
| Decision observation loop (`collect_session_observations`, 24 sessions) | 216 SQL | 15,810,560 B | 24 observation-page SELECTs + 24× (BEGIN, 3× user_version, identity, retention, max-seq, ROLLBACK) = 9 statements/session |
| Sidecars/response (`decision_reviews`, `decision_visit_state`) | 0 profiled SQL (direct sidecar code) | ~0 B | 0.56 ms combined wall; no archive bytes; no sidecar read bytes in strace sample |
| Unattributed/tail | — | 4,096 B | read outside mark window (shutdown/close path) |
| **Total warm startup** | **618 SQL** | **16,806,188 B** | Matches clean `/proc/io` logical 16,815,054 B minus ~9 KB non-archive reads |

Observation-page query average bytes are phase-derived (total phase bytes / number of observation-page SELECTs in that phase), not a per-statement SQLite page counter; the SQL phase count and strace byte totals are exact. No per-statement byte total is claimed beyond these group averages.

## Idle archive reads (small fixture, fresh 5 s window)

Run with the clean release candidate copy and baseline using the unmodified `decision_load.run_idle_scenario` (5 s after roster, separate cloned fixture each):

| Metric (small, 5 s idle archive) | Baseline | Candidate `488b7a1b` |
| --- | ---: | ---: |
| Logical reads | 0 B | 1,056,868 B (211,369.8 B/s) |
| Physical reads | 0 B | 114,688 B |
| CPU | 0.0% | 0.6% |
| RSS peak / median | 18.14 / 18.14 MiB | 24.72 / 22.27 MiB |
| Open FD delta | 0 | +2 (13 → 15) |
| Decoded paints | 2 | 0 (42 PTY bytes) |

This matches E3's small candidate idle reading exactly (1,056,868 B / 211,369 B/s, +2 FDs) and confirms the hidden background refresh path (`workspace.rs:1539-1574`, `workspace.rs:1831-1872`) still reads the archive while decision Home is visible/idle.

## Large context from E3 raw reports (historical, `b744c61f`, not re-seeded)

No 1M-observation fixture was created for FIX-1. `/tmp/opencode/e3-final-baseline.json` and `/tmp/opencode/e3-final-candidate.json` are the only large-workload evidence here; they measured candidate `b744c61f` (binary SHA `c898c393...`) vs the same pinned baseline (`7e4e15c5...`), identical small/large fixture digests `b60916a0...` / `73e802e4...`. The diff from `b744c61f` to `488b7a1b` in the startup files (`decision_page.rs`, `workspace.rs`, `lib.rs`) is formatting/privacy-scoping/bookmark-timeout changes; the startup read pattern is unchanged, but these large numbers are **historical context, not a new measurement at `488b7a1b`**.

| Large workload (`b744c61f` E3 raw) | Baseline | Candidate `b744c61f` | Delta |
| --- | ---: | ---: | ---: |
| Cold first-selectable p50 / p95 | 21.751 / 26.677 ms | 1,739.360 / 3,099.614 ms | +7896.7% p50 |
| Warm first-selectable p50 / p95 | 16.864 / 23.895 ms | 209.390 / 372.489 ms | +1141.7% p50 / +1458.8% p95 |
| Cold RSS p50 / p95 | 14.18 / 14.37 MiB | 39.32 / 39.47 MiB | +177.3% p50 |
| Warm RSS p50 / p95 | 16.89 / 17.37 MiB | 39.46 / 39.83 MiB | +133.6% p50 / +129.3% p95 |
| Cold logical / physical reads p50 | 246,601 / 274,432 B | 83,096,497 / 48,074,752 B | +33596.7% / +17417.9% |
| Warm logical reads p50 | 709,549 B | 83,076,017 B | +7605.5% |
| Idle archive logical read / 5 s | 1,638 B/s (8,192 B) | 572,628 B/s (2,863,204 B) | +2.86 MB / 5 s; +2 FDs |
| Paused large collector cockpit reads | 60 B/s | 1,429,338 B/s (2,859,228 B / 2 s) | hidden refresh during pause |
| E3 pre-registered release gate | — | **FAIL (blocked)** | all 8 startup/RSS metrics fail; scroll p95 passes |

E3 raw paths: `/tmp/opencode/e3-final-baseline.json`, `/tmp/opencode/e3-final-candidate.json`. Its own report remains `docs/reviews/decision-performance.md`.

## Debug vs release

The existing debug binary was run on the same small fixture through the same wrapper (`n=5` warm with 1 warmup, `n=3` cold; debug timings are much larger and noisier; **not release evidence**):

| Build/profile | Warm first-selectable p50 / p95 (ms) | Warm RSS p50 (MiB) | Warm logical reads p50 (B) | Warm CPU p50 (s) | Cold p50 (ms) / RSS p50 (MiB) |
| --- | ---: | ---: | ---: | ---: | --- |
| Release candidate `488b7a1b` | 62.650–128.547 / 130.087–139.253 (batches) | 23.30–24.82 | 16,815,054 | 0.05 | 129.611 / 24.64 |
| Debug candidate (existing F1 build) | 385.996 / 481.566 | 48.27 | 16,819,109 | 0.30 | 303.182 / 48.19 |

Debug executes the same query/read pattern (logical reads essentially identical at ~16.82 MB), but ~3–6× slower latency, ~2× RSS and ~6× CPU on this host; it is reported only to separate debug from release claims and is not used for any gate or release statement.

## Blockers for bounded summary / progressive loader work (precise links)

1. **No typed summary or progressive response exists yet at `488b7a1b`.** `crates/applications/agenturm-app/src/decision_page.rs:426` exposes only `load_decision_page` (full page); there is no `load_decision_summary_page` and `DecisionPageModel` has no `evidence_pending` field (grep confirms no `evidence_pending` / `load_decision_summary_page` in app/UI sources). `crates/applications/agenturm-app/src/decision_loader.rs:20` still has `#![allow(dead_code)]` and `DecisionLoader` has no production callers (`decision_loader.rs:494-620` used only in module tests). `crates/applications/agenturm-ui/src/workspace.rs:337-350` `DecisionHomePage` has no `progressive`/pending marker field; `workspace.rs:7056-7066` submits one `DecisionHome` request and `workspace.rs:2320-2321`/`5902-5960` apply one full page.
2. **Full-page path always performs the 24×500 observation fan-out before returning.** `decision_page.rs:500-517` limits to `MAX_INBOX_SESSIONS = 24` / `INBOX_OBSERVATION_LIMIT = 500` (`evidence_inbox_page.rs:61-62`) and calls `collect_session_observations`; `decision_page.rs:1274-1291` builds each observation query and `decision_page.rs:1293-1343` loops sequentially over all sessions. Measured cost: **15,810,560 B archive reads, 31.8 ms median, 216 SQL statements** on the small fixture; on E3 large this path grew to 83 MB logical reads. A summary must not call this loop; it needs bounded indexed session/pending summaries/lifecycle facts (interface FIX-2) and preserve 25th-session/500-observation/worker-source isolation on the full follow-up (FIX-2/FIX-3).
3. **Even the session page query is not cheap as written:** `decision_page.rs:438-442` calls `Store::query_roster_sessions` (`session_catalog.rs:374`/`392`), which emits **86 SQL statements and reads 147,456 B** for 24 rows (24 summary keys + 72 lifecycle/fact SELECTs + 4 source-gap + metadata). The baseline has a lighter `session_roster_preview` path (`session_catalog.rs:380`, used at `lib.rs:2217-2233`) for first paint; candidate decision Home does not use it. The summary entry needs a genuinely bounded indexed projection, not just a renamed full roster query.
4. **Enrichment is a second heavy query fan-out that is currently synchronous before first row:** `decision_page.rs:479-481` calls `enrich_session_catalog`; the callee (`lib.rs:2834-3053`) opens review ledger/pending/title/activity/native projections and issues **25 observation-page SELECTs**, 55 `PRAGMA user_version`, 29 history-identity lookups and repeated retention/write-lock metadata = **216 SQL statements, 753,664 B, 17.69 ms median (22.7%)**. A summary path needs bounded title/project/runtime labels without this fan-out, or must publish honest pending rows before enrichment. Basic rows are ready internally at ~4.7–5.0 ms but withheld until the full page completes.
5. **UI result polling adds a 36–57 ms block and creates the 62 vs 127+ ms cliff.** `workspace.rs:7146` checks results only once per loop; `workspace.rs:7205` sets `result_poll = 8 ms`; `workspace.rs:7316-7318` doubles it (8→16→32→64 ms) and `workspace.rs:6824-6837` returns it while waiting; `workspace.rs:7095-7163` never wakes crossterm on reader completion. Measured `response_built`→PTY frame median **48.27 ms** (36.02–57.22 ms). A progressive summary response alone will still be delayed to the next poll tick unless FIX-3/integration adds an explicit wake or a bounded first-response poll; otherwise a 5 ms summary can still paint at ~62 ms.
6. **Progressive replacement/fencing is not wired in the UI.** `workspace.rs:7056-7066` sends one request; `DecisionHomePage` has no progressive flag; `apply_decision_home` (`workspace.rs:5902-5960`) replaces `decision_home`, `decision_visits`, `decision_reviews`, health and selection together; there is no summary-then-full update path preserving exact owner/filter/scroll/visit state. FIX-3 must publish summary first and full later through the generation-fenced contract, and integration must add the UI replacement contract (`REMEDIATION_INTERFACE.md` §3). Without this, first-row == useful-evidence as measured.
7. **Hidden roster refresh / stale decision Home remains a blocker for long-lived archive reads.** `workspace.rs:1539-1574` (`refresh_roster_if_due`) excludes active `decision_home` only while `pending` is `DecisionHome`; after startup it requests `Sessions(None)` on wakes, and `finish_refresh` (`workspace.rs:1831-1872`) updates only `self.agents`; decision Home only refreshes on explicit `R` (`workspace.rs:3938-3946`). Fresh small idle measurement: 211,369.8 B/s logical reads, +2 FDs, 0 paints vs baseline 0 B. E3 large: 572,628 B/s idle, 1,429,338 B/s during paused collector. FIX-4 refresh policy and FIX-3 loader wiring must close this; the unused `DecisionLoader` should be wired or removed.
8. **Sidecar work is synchronous on the response path (small here, still avoidable):** `lib.rs:2476-2478` calls `decision_home_input`, `decision_reviews`, and `decision_visit_state` after the load; `decision_visit_state` (`decision_page.rs:1208-1227`) opens `DecisionVisits`/bookmark sidecar and can acknowledge first visit. Measured combined ~0.56 ms and ~0 archive bytes on this fixture, but it must stay off the summary/first-row critical path.
9. **Harness parity remains open:** stock `decision_load.py` usage-only history gives candidate decision Home no selectable row; this profile used the reconstructed decision-bearing adapter disclosed above (E3 wrapper unavailable; digest differs). FIX-6 owns stock parity; no threshold/script change was made here.

## Uncertainty, noise, and limitations

- Shared host with concurrent build/test jobs; batch load averages ranged 3.2–5.6 (and 7.3–7.9 during the idle runs). CPU governor `powersave` and SMT/host contention change backend speed; candidate warm PTY latency is bimodal because backend completion crosses the 62 ms polling tick. Treat candidate p50 as a **range 62.65–128.55 ms** and p95 as **130.09–139.25 ms** across batches; clean probe first row was 62.52 ms median (n=3) and earlier 127.71 ms. All batches fail the <=10% gate; no single number is cherry-picked.
- Baseline logical reads at the roster snapshot are race-prone (345k–857k B) because baseline publishes a progressive preview before enrichment/background refresh finishes; E3 measured 385,965 B with a quieter host. Candidate logical reads are identical across warm runs (16,815,054 B; 56 B difference in later batches).
- Instrumented release build adds a counting allocator, SQLite profile callback, phase marks and `/proc` reads/writes; it is a release build with temporary introspection, not the clean binary. It added ~43 KB logical reads, ~76 KB log writes and measurable CPU (clean warm CPU ~0.05–0.06 s vs instrumented probe CPU ~0.06–0.09 s; instrumented probe first row ~132 ms vs clean 62–128 ms). Use clean tables for gate-like absolute latency/RSS/reads and instrumented table for **shares/attribution** with this bias disclosed. SQLite profile timings quantized to ~1 ms; query counts and strace byte totals are exact. Rust allocation counts exclude SQLite C allocations; peak Rust live 4.84 MiB vs VmHWM ~24.5 MiB.
- `strace` run adds syscall overhead (PTY first row 226.7 ms in that run) and wraps the process; its archive read-byte phase attribution is exact for `history.sqlite` reads, while phase timing shares come from the non-strace instrumented runs.
- Cold class evicts history DB/WAL/SHM with `posix_fadvise(DONTNEED)` only; executable/shared libraries remain warm; not root `drop_caches`. Cold timing on this host is noisy (candidate cold runs 129.6 ms p50 but one 208.7 ms; instrumented cold range 103–614 ms). Physical read bytes are stable (~3.74 MB candidate).
- Small fixture only for new measurements; large numbers are E3 raw context at `b744c61f`, not re-measured at `488b7a1b`. No operator archive, prompt, transcript, network, live provider, or human timing was used. Synthetic PTY measurements are not human-productivity claims.
- Local only: no push, PR, remote, release, Beads write, or source/benchmark edits; temporary instrumentation was reverted; workspace clean except this report's files. Wiring needed: **none** (docs only).

## Evidence artifacts (outside repository, non-committed)

- `/tmp/opencode/fix42-seed.log`, `/tmp/opencode/fix42-profile/seed.json` — fixture manifest.
- `/tmp/opencode/fix42-{baseline,candidate}-{warm,warm2,warm3,warm4,cold}*.json` and `.log` — clean release batches.
- `/tmp/opencode/fix42-{baseline,candidate}-idle.json` — 5 s idle runs.
- `/tmp/opencode/fix42-debug-{warm,cold}.json` — debug runs.
- `/tmp/opencode/fix42-phases-warm-{1..7}.jsonl`, `/tmp/opencode/fix42-phases-cold-{1..3}.jsonl`, `/tmp/opencode/fix42-phases-strace.jsonl` — phase logs; `/tmp/opencode/fix42-strace-warm.*` — syscall trace.
- `/tmp/opencode/fix42-probe-*.json` — PTY frame/screen captures (first-row vs useful-evidence).
- `/tmp/opencode/e3-final-baseline.json`, `/tmp/opencode/e3-final-candidate.json` — pre-existing E3 raw reports used for large context.
