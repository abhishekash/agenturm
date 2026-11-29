# Responsive cockpit: implementation and qualification

29 November 2026 · Linux x86-64 · baseline `3b8bea8`

The first useful screen is now independent of most roster metadata. Once the session keys and retained facts are ready, the roster is selectable. Titles, projects, review and attention status update those same rows later. While status is unresolved, the UI does not label a session clear. The foreground and refresh readers have independent SQLite connections; superseding an active SQLite read cancels its statement. Writes remain ordered.

Press **P** or activate **Prompts** to open the latest local request. **[** and **]** read adjacent prompts, clear the previous text immediately, and keep navigation available. **Esc** returns to the launching view. The Linux local prompt reader still verifies the exact source, session, event, and revision, including on histories with a revoked private-content grant. Grant-gated tool and telemetry previews were not converted to grant-free reads.

## Storage

Schema 30 installs a small catalog and resumes backfill from a committed position in bounded writer transactions. Current pages come from the ordered summary index once ready. Readers retain the historical path for older archives, incomplete backfill, and cursors pinned before a write. Admission and retention update the affected keys within their own transaction. One-shot writers can leave backfill in progress; a running local collector advances it on every tick, including idle ticks. No migration command is required.

The release storage workload uses exactly one million synthetic observations, with skew, source collisions and tied timestamps. It compares the current page and its cursor against the historical aggregate after a real single-event admission, including source restrictions and the pre-append cursor. The acceptance assertion counts SQLite work for both the roster and its fact lookups. Ordinary tests also cover interrupted backfill, concurrent admissions, corrections, pruning and restoring a partially built catalog.

## Process boundary

An explicitly installed Linux user service now owns both the collector and the loopback OTLP receiver. A matching cockpit attaches without replacing or restarting the unit; an unmanaged cockpit uses embedded collection. Plain `collect --watch` remains listener-free with its configured retention policy. Upgrade older units through the existing `agenturm service install` command if they should enable capture. The cockpit does not auto-install a service: grant-fenced private previews still need a secure path to the writer, and a normal launch must not silently disable them. An explicit archive opens read-only and starts neither service nor receiver.

The isolated process test sends metrics, traces and logs with no cockpit running, follows a native source, opens two cockpits on the resulting history, restarts the collector and replays an acknowledged export. It verifies retained counts, cursor advancement and one owner. It runs a real collector child and exercises the unit contract through a fixture manager; it does not reconfigure the host's systemd user manager.

## Measurements

### SQLite: one million retained observations, one append

| Release operation | Aggregate p50 / p95 | Indexed p50 / p95 |
| --- | ---: | ---: |
| Single-event commit | 102.19 / 117.81 ms | 109.84 / 126.93 ms |
| 200-session refresh after the commit | 1,973.45 / 2,808.42 ms | 1.29 / 1.90 ms |

Four alternating runs per arm, with equivalent seeded copies and a warmed reader per run. The measured median ingestion increment was **7.65 ms (+7.49%)**, not a general throughput estimate. The indexed path recorded 200 summary scan steps, zero observation full-scan steps, zero sorts, and 12,319 combined VM steps including indexed lifecycle and relationship lookups. Schema installation was 14.5 ms; backfill was 3.77 s with a longest writer step of 48.4 ms and 52 KiB of checkpointed growth on this fixture. The separately paced live upgrade and backfill below took 11.9 s. Those upgrade times are not startup samples.

### Terminal: 80×24 PTY, release builds

| Scenario and action | p50 | p95 |
| --- | ---: | ---: |
| Baseline, one-million-observation archive: first selectable roster | 4,015.16 ms | 43,588.54 ms |
| Indexed, migrated million-observation archive: first selectable roster | 13.33 ms | 16.21 ms |
| Indexed, million-observation live history with collector running: first selectable roster | 12.38 ms | 16.03 ms |
| Same live history: P to reader | 0.35 ms | 0.71 ms |
| Same live history: P to verified prompt text | 17.50 ms | 18.12 ms |
| Same live history: [ to adjacent prompt text | 8.79 ms | 10.86 ms |
| Same live history: Esc back from the reader | 5.27 ms | 10.27 ms |
| Same live history: Enter to ready inspector | 9.15 ms | 11.56 ms |
| Same live history: Esc back from the inspector | 6.46 ms | 12.98 ms |
| Same live history: quit to process exit | 2.15 ms | 3.22 ms |

Twelve runs per scenario. The live workload appended a prompt through the configured source, moving its session above the first-page boundary, and acknowledged nine synthetic metric exports during interactive sampling. The source's prior content revocation remained in force. The candidate archive and live startup values use migrated synthetic fixtures and warm filesystem runs. Desktop load varied, especially for the baseline archive; the controlled SQLite comparison is a better measure of storage work. The PTY sees cells decoded from terminal output, not their display time in a terminal emulator.

The separate 200-session / 20,000-observation archive stayed at schema 28 to cover the legacy read path. Selectable-roster p95 was 306.14 ms baseline and 124.51 ms candidate. Down-to-first-output p95 was 2.15 and 1.76 ms respectively over 180 keys per build; this is a terminal-output proxy, not a measurement of selection movement during sustained ingestion. Release `TestBackend` render-only p95 for a 1,000-row roster at 120×32 went from 27.52 to 0.93 ms; filtered evidence went from 3.63 to 0.66 ms. Deterministic render tests additionally cover Unicode, focus, and resize at 60×18, 80×24 and 120×32.

Workspace qualification: 1,077 tests passed and four opt-in tests were skipped in the ordinary run. Workspace/all-target Clippy and formatting checks passed.

## Reproduce

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked -p agenturm-store \
  benchmark_million_observation_roster -- --ignored --nocapture

python -m pip install pyte==0.8.2  # use a temporary virtual environment
python scripts/benchmark-cockpit.py ./target/release/agenturm \
  --archive /path/to/synthetic/history.sqlite --runs 12
```

The PTY harness accepts an isolated synthetic `--fixture-home` for live prompt tests. Pass the expected latest and older synthetic text as short `--latest-prompt` and `--older-prompt` tokens, and `--moves 0` to use the initially selected row. It reports counts and durations only; it does not save PTY output. Fixture setup and SQLite backfill are outside the steady-state samples. Terminal-emulator presentation is not included.

## Remaining qualification

- Add a writer-fenced private-preview transport before automatically installing or switching a cockpit to the managed daemon. Qualify the actual systemd deployment separately from the process fixture.
- The deterministic tests hold a roster refresh and enrichment open while exercising movement, prompt and inspector navigation. The PTY and SQLite runs are complementary, not a wall-clock measurement of those deliberately stalled tests. They do not split every foreground sample into queue, SQLite, native read, model and terminal phases.
- Measure cold-cache startup, sustained collector CPU/throughput, WAL checkpoint progress, and retention under long-running real workloads before tuning source rotation or maintenance further. Do not extrapolate the synthetic percentiles to all histories or terminals.

[Self-contained HTML](cockpit-performance-results.html) · [Plan](cockpit-performance-plan.html) · [Baseline audit](cockpit-performance-audit.html)
