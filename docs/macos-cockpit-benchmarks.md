# macOS cockpit performance, idle cost and wake recovery (D-035)

[Self-contained HTML](macos-cockpit-benchmarks.html)

This document defines the reproducible release-mode benchmark for D-035 and its
budgets. It adds synthetic fixtures and scenarios only; it does not change
product behavior. Native Apple Silicon results must be measured by the macOS
orchestrator runner and recorded in Beads before D-035/D-036 close. Linux runs
exercise the same harness and invariants, but are not macOS evidence.

## What the harness measures

`scripts/benchmark-macos-cockpit.py` builds on the existing PTY cell-diff
harness (`scripts/benchmark-cockpit.py`), an isolated synthetic HOME and two
deterministic synthetic sources:

- A Pi JSONL session that supplies a selectable roster row, two local prompts
  and a native `session_info` rename event.
- `scripts/benchmark_macos_source.py`, a small configured-root adapter that
  emits deterministic usage observations from a synthetic count file. It makes
  high-rate writes, missing-source recovery and process-suspend drain checks
  exact: every expected sequence number must be present exactly once and the
  durable source cursor must equal the final count.

The user and collector run as separate processes. UI scenarios open an explicit
`--db` cockpit (no embedded collector); collector scenarios run
`agenturm collect --watch` on a fresh synthetic source. This keeps collector and
UI costs distinct. The default fixture is seeded with `--seed 35035` at 200
sessions and 20,000 observations (matching the existing quick synthetic
history), with fixed UTC timestamps, deterministic session IDs and a SHA-256
fixture digest. `--observations` may be raised or lowered (minimum 199) for
small smoke runs; the native qualification command uses 20,000.

Fixture generation requires a new or empty work directory, refuses the
operator HOME and rejects operator histories. The JSON report contains only
counts, durations, hashes and synthetic metadata: it omits prompt text, title
text and absolute fixture paths, and checks for those markers before writing.

## Scenarios and metrics

| Scenario | Process | Actions and measurements |
| --- | --- | --- |
| `large-history` | UI | One cold first roster (first launch after seeding, no OS page-cache purge) plus `--runs` warm launches after one unmeasured warm-up. Reports `first_roster_cold_ms` and `first_roster_warm_ms`. |
| `prompt-rename` | UI + separate collector | Warm launches measure visible Down/Up selection (`roster_selection_ms`), `P` to reader (`prompt_reader_ms`), prompt reveal (`prompt_reveal_ms`), `[`/`]` page (`prompt_page_ms`), Esc back (`prompt_back_ms`), and an appended Pi `session_info` rename to updated roster title (`rename_refresh_ms`). |
| `idle` | UI then collector | Samples CPU, RSS, disk reads, wakeups/context-switch proxy, open descriptors and threads over an equal idle interval. Verifies the UI still responds to a selection key after idling. |
| `high-rate` | collector | Writes `--burst-rate` synthetic observations per second for `--burst-seconds`, drains to the exact final count/cursor, records drain latency and resource use over `--duration`. |
| `missing-source` | collector + UI | Starts with an absent configured root, verifies no fabricated events, recreates it with 100 events and verifies exact drain. Separately removes the Pi source in an open UI and measures the missing-source prompt refusal (`prompt_missing_source_ms`). |
| `sleep-resume` | collector | Suspends the collector with `SIGSTOP`, writes 20 events during suspension, resumes with `SIGCONT`, and verifies exact once-only drain and descriptor stability. This is a process-suspension proxy, not OS sleep/wake. |
| `watch-modes` | collector | Runs the same burst and interval in event and forced-fallback (`AGENTURM_COLLECTOR_WATCH=fallback`) arms over equal durations and compares drain, CPU, RSS, wakeups and descriptors. macOS event mode uses the native FSEvents watcher; Linux records the event arm as `fallback-no-native-backend`. |

Every scenario records sample counts; median and p95 are reported only when at
least five samples exist (`p95` is `null` for smaller samples). Each drain
record includes expected/observed/distinct event counts, final cursor,
duplicates, missed events and a pass/fail bit. Resource summaries include first
and second half CPU, peak/median RSS, disk-read delta/rate, wakeup delta/rate,
open-descriptor first/last/max, a leak check (`last <= first + 2`), and any
unavailable platform counters instead of fabricated values.

Report metadata records OS and kernel, architecture, chip, memory, AC/battery
and low-power mode (`pmset` on macOS, sysfs on Linux), binary version/profile/
SHA-256, plugin host and Pi adapter SHA-256, git SHA/dirty state, relevant
`RUSTFLAGS`/Cargo release profile environment variables, rustc version, fixture
seed/digest/retained observation and session counts, source/database sizes and
file counts. Energy claims are limited to CPU time and wakeup/context-switch
counters; the harness has no power meter measurement.

## Budgets and regression policy

Existing repository user-visible targets come from
[the cockpit performance plan](cockpit-performance-plan.md). They apply to
release builds with `--runs 12` (the default); p95 requires at least five
samples, otherwise the decision is `insufficient_samples`.

| Measurement | Budget | Source |
| --- | ---: | --- |
| Warm first selectable roster p95 | ≤ 500 ms | cockpit-performance-plan.md |
| Selection movement p95 | ≤ 16 ms | cockpit-performance-plan.md |
| `P` to prompt reader p95 | ≤ 50 ms | cockpit-performance-plan.md |
| `P` to verified prompt text p95 | ≤ 150 ms | cockpit-performance-plan.md |
| Adjacent prompt page text p95 | ≤ 150 ms | cockpit-performance-plan.md |
| Prompt back to roster p95 | ≤ 16 ms | cockpit-performance-plan.md |

Metrics without an existing repository target are judged against a
reproducible baseline report passed with `--baseline <report.json>`. The first
run without a baseline records `baseline_recorded` decisions and exits 0. Each
subsequent run compares the same scenario/role/arm/metric with a regression
tolerance of `max(relative × baseline, absolute)`:

| Metric group | Relative | Absolute floor |
| --- | ---: | ---: |
| Cold first roster, rename refresh, missing-source prompt refusal, drain latency | 25% | 50 ms |
| Idle/busy CPU percent | 25% | 1 percentage point |
| Peak RSS | 15% | 16 MiB |
| Disk read bytes/s | 50% | 4 KiB/s |
| Wakeups/context-switch proxy per second | 25% | 1/s |
| Open descriptors max | 0% | +2 descriptors |

Drain invariants (no missed/duplicate events and matching cursor), clean
collector exit and the open-descriptor leak check are hard checks. Any hard
budget failure, drain failure, leak or baseline regression is listed under
`regressions` with `blocker_target: "D-036"` and exits nonzero. File a measured
regression as a Beads blocker of D-036 and rerun the identical scenario after
an optimization; only optimize measured failures.

## Exact native release-mode workflow

Run these commands on the native Apple Silicon runner from the integrated
revision, in a fresh shell. They use no paid credentials, certificates or
Apple developer account. The benchmark needs a release binary directory
containing `agenturm`, `agenturm-plugin-host` and `agenturm-pi-harness`, plus a
Python environment with `pyte==0.8.2`.

```sh
set -euo pipefail
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]]
rustup toolchain install 1.100.0 --profile minimal
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release --locked \
  --target-dir "$RUNNER_TEMP/d035-target" \
  --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness
python3 -m venv "$RUNNER_TEMP/d035-venv"
"$RUNNER_TEMP/d035-venv/bin/python" -m pip install --disable-pip-version-check pyte==0.8.2

python3 scripts/benchmark-cockpit.py --help
python3 scripts/benchmark-cockpit-reference.py --help
python3 scripts/benchmark-macos-cockpit.py --help

mkdir -p "$RUNNER_TEMP/d035"
"$RUNNER_TEMP/d035-venv/bin/python" scripts/benchmark-macos-cockpit.py \
  --binary-dir "$RUNNER_TEMP/d035-target/release" \
  --work-dir "$RUNNER_TEMP/d035/work-baseline" \
  --report "$RUNNER_TEMP/d035/baseline.json" \
  --seed 35035 --observations 20000 --runs 12 --duration 5 \
  --burst-rate 200 --burst-seconds 2 \
  --collector-interval-ms 250 --mode-interval-ms 2000 --mode-repeats 1 \
  --sample-interval 0.25
```

To compare a candidate against that baseline, rerun the same command with a
different empty `--work-dir`, `--report "$RUNNER_TEMP/d035/candidate.json"` and
add `--baseline "$RUNNER_TEMP/d035/baseline.json"`. A qualified candidate
bundle may be substituted for the cargo build directory after verifying its
archive checksum and unpacking it:

```sh
gh run download <run-id> -n agenturm-rust-macos-aarch64-candidate -D "$RUNNER_TEMP/d035-bundle"
(cd "$RUNNER_TEMP/d035-bundle" && shasum -a 256 --check ./*.tar.gz.sha256 && tar -xzf ./*.tar.gz)
bundle=$(find "$RUNNER_TEMP/d035-bundle" -maxdepth 1 -type d -name 'agenturm-*-macos-aarch64' -print -quit)
"$RUNNER_TEMP/d035-venv/bin/python" scripts/benchmark-macos-cockpit.py \
  --binary-dir "$bundle/bin" --work-dir "$RUNNER_TEMP/d035/work-candidate" \
  --report "$RUNNER_TEMP/d035/candidate.json" \
  --baseline "$RUNNER_TEMP/d035/baseline.json" \
  --seed 35035 --observations 20000 --runs 12 --duration 5 \
  --burst-rate 200 --burst-seconds 2 --collector-interval-ms 250 \
  --mode-interval-ms 2000 --mode-repeats 1 --sample-interval 0.25
```

Use a quiet, on-power runner for qualification and record the power state from
`report.json`. The script reads `pmset -g` / `pmset -g batt` on macOS and
reports `lowpowermode` and AC/battery source; it does not change power settings.
Actual OS suspend/wake is not automated by this script. The `sleep-resume`
scenario uses `SIGSTOP`/`SIGCONT`; if native OS sleep/wake numbers are required,
run the same drain scenario on a dedicated Mac under an operator-approved sleep
window and report it separately from the proxy, alongside the deterministic
D-022 lifecycle tests.

## Local Linux checks (not native macOS evidence)

These checks work on Linux and are safe in CI:

```sh
python3 scripts/benchmark-cockpit.py --help
python3 scripts/benchmark-cockpit-reference.py --help
python3 scripts/benchmark-macos-cockpit.py --help
python3 -m py_compile scripts/macos_candidate_cockpit.py \
  scripts/benchmark_macos_source.py scripts/benchmark-macos-cockpit.py
python3 -m unittest scripts/test_benchmark_macos_cockpit.py -v
# With a Linux release build directory and pyte==0.8.2 installed:
python3 scripts/benchmark-macos-cockpit.py --binary-dir "$BIN_DIR" \
  --work-dir /tmp/agenturm-d035-linux --report /tmp/agenturm-d035-linux.json \
  --seed 35035 --observations 20000 --runs 12 --duration 5 \
  --burst-rate 200 --burst-seconds 2 --collector-interval-ms 250 \
  --mode-interval-ms 2000 --sample-interval 0.25
```

On Linux the event arm is labelled `fallback-no-native-backend`; it is a
matching baseline and drain-correctness check, not proof of Darwin FSEvents
behavior. The existing Linux `reference_cockpit_under_ingest` and one-million
row store benchmarks remain unchanged.

## Native evidence to attach to D-035

Record in Beads before closing:

- Runner URL, runner OS/architecture, chip, memory and power mode from
  `metadata.environment`;
- git SHA, binary version/profile/SHA-256, build flags and fixture
  seed/digest/observation count/sizes;
- the exact commands above and whether a bundle or cargo release directory was
  used;
- baseline and candidate report paths (or JSON artifacts), sample counts,
  medians/p95s, resource summaries and drain records;
- every budget/baseline decision and any `regressions` filed as D-036 blockers;
- explicit statement that any `SIGSTOP`/`SIGCONT` result is a proxy, and that
  Linux results are cross-checks only.

Native results are deliberately absent here until the orchestrator runs the
macOS benchmark on its runner; do not infer macOS timings or energy claims from
Linux or synthetic proxies.
