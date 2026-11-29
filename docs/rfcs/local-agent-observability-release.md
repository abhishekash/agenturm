# Observability cockpit release checks

[Self-contained HTML](local-agent-observability-release.html) · [Build guide](local-agent-observability-build-guide.md) · [Provider qualification](local-agent-observability-qualification.html) · [Facilitator protocol and blank results form](local-agent-observability-trial.html)

## Launch decision

**Keep All agents as the default.** Open Home from the command palette (`:`, then **Home**). `1` still returns to All agents. In a request or an exact-turn review, `g` opens permission history, Enter opens the selected event at its saved snapshot, and Esc returns one level.

The automated fixtures are ready for an opt-in evaluation, not a replacement for the [human release trial](local-agent-observability-roadmap.md#how-to-decide-whether-to-ship-it). The five-developer triage and permission-comprehension tests and the week of voluntary use have not run. No native Kiro client or versioned consent transcript was available; native allow-once, denial and retry remain unqualified. The Kiro replay proves matched closure, not a permission answer. The cockpit does not infer who answered, what scope applies now, or whether a command ran without evidence of that outcome.

## Automated evidence

- The real cockpit PTY replays the four-session store from normal launch through Home, request, live permission updates, a tool result, and exact-turn review. It checks CLI request identity, keyboard return, and resizing while reading evidence. Degraded replays cover request-only capture, a denied attempt and retry, and an unlocatable delegated worker.
- The independent scenario goes through the configured catalog, process host, adapter, collector, and durable reader. It checks the same decision and linked outcome, then replays without a decision. Unsupported terminal handoff stays unavailable. A reported tool result is not a substitute for a permission decision.
- Review explains the observed order of the Pi check and edit. An ordinary screen shows the admitted file count, not the private path. The exact edit can reveal `src/routes.rs` only through the existing verified content reader. A Pi edit target is not independent proof of a filesystem write.
- The regular workspace suite checks paginated/replayed requests, expired and replaced history proofs, empty and partial views, and human-readable labels without altering machine identity. These tests use synthetic data and perform no real provider actions.

### Four-session smoke timings

Warm release PTY samples on the four-session synthetic fixture. These are regression checks, not terminal-emulator presentation timings. Discovery delay is not included in the receipt measurement.

| Measurement | Samples | p95 |
| --- | ---: | ---: |
| Launch to populated All agents | 12 | 82.75 ms |
| Selection in All agents | 72 | 1.34 ms |
| Enter in the palette to selectable Home | 12 | 0.46 ms |
| Selection on Home | 72 | 2.13 ms |
| Enter on Home to request detail | 12 | 0.51 ms |
| Receipt to visible request in the existing open-roster PTY fixture | 24 | 255 ms |

The one-million-observation storage benchmark also passed: the indexed 200-row post-append refresh took 1.56 ms p95 over four rounds (aggregate comparison: 2,589 ms p95). That is SQLite query time, not end-to-end Home startup.

### Sustained reference-load benchmark

**Passed twice on the measured Linux x86-64 host (Core i7-1165G7).** The real release cockpit opened a migrated one-million-observation history with the same skew and timestamp ties as the storage benchmark. Each arm used 12 warm launches after one warm-up, 72 visible selection movements, and 12 durable request arrivals. A separate writer held the collector lease and added unrelated activity through real store commits. The table shows the second run: 43 batches / 688 observations over 6.80 seconds in the busy arm, about 101 observations/s. The first run sustained about 65 observations/s and also passed. The idle arm had no background writes. No real provider data was used.

| Metric | Idle p50 / p95 (ms) | Busy p50 / p95 (ms) | p95 target |
| --- | ---: | ---: | ---: |
| Launch to selectable All agents | 47.29 / 57.70 | 29.19 / 66.33 | 500 ms |
| Launch to selectable Home (including automated palette navigation) | 79.51 / 90.61 | 52.88 / 105.38 | 500 ms |
| Home key to visible selection | 0.40 / 4.01 | 0.42 / 4.83 | 16 ms |
| Enter on Home to visible request detail | 0.46 / 0.74 | 0.45 / 0.67 | 50 ms |
| Durable request receipt to visible row | 106.95 / 118.15 | 71.84 / 279.64 | 2,000 ms |
| Fixture writer command to durable receipt | 100.86 / 118.06 | 140.30 / 175.37 | Diagnostic only |

The receipt clock starts after the store commit returns. The writer-command measurement includes local queueing and storage work; it is not native provider discovery latency, which this run did not exercise. These samples measure decoded PTY cells and exclude seed creation, migration, prompt-source reads, and terminal-emulator rendering. They qualify this bounded synthetic workload, not arbitrary production traffic.

## Reproduce

Run the [workspace checks](../../CONTRIBUTING.md) and `sh scripts/validate-session-attention-demo.sh` first. To run the Linux PTY tests, point `AGENTURM_TEST_PYTHON` at a Python virtual environment with `pyte==0.8.2`. Build the standalone host and adapter first, and set `AGENTURM_RUNTIME_PLUGIN_HOST` and `AGENTURM_RUNTIME_STANDALONE_ADAPTER` to their absolute binary paths as in [CI](../../.github/workflows/ci.yml).

```sh
cargo test --locked -p agenturm-app --test attention -- --ignored --exact observability_demo::attention_demo_release_story_through_cockpit
cargo test --locked -p agenturm-app --test attention -- --ignored --exact observability_demo::attention_demo_degraded_story_through_cockpit
cargo test --locked -p agenturm-app --test configured_collection -- --ignored --exact configured_cockpit::standalone_configured_cockpit_release_story
cargo test --locked -p agenturm-app --test configured_collection standalone_harness_
cargo test --release --locked -p agenturm-app --test attention live_fixture_receipt_to_visible_roster_latency -- --ignored --nocapture
AGENTURM_CATALOG_BENCH_REPEATS=4 cargo test --release --locked -p agenturm-store benchmark_million_observation_roster -- --ignored --nocapture
```

Run the sustained benchmark in a fresh temporary directory containing only the generated fixture. The seed step prepares both projections outside the measured interval. The runner requires exactly one million starting observations; reseed a fresh directory for a second run.

```sh
root=$(mktemp -d /tmp/agenturm-reference.XXXXXX)
trap 'rm -rf -- "$root"' EXIT
mkdir "$root/home"
python3 -m venv "$root/venv"
"$root/venv/bin/python" -m pip install pyte==0.8.2
export AGENTURM_REFERENCE_HOME="$root/home"
export AGENTURM_TEST_PYTHON="$root/venv/bin/python"
cargo test --release --locked -p agenturm-store seed_reference_cockpit_history -- --ignored --nocapture
cargo test --release --locked -p agenturm-app --test cockpit_reference -- --ignored --exact reference_cockpit_under_ingest --nocapture
```

Use the [existing PTY benchmark](../../scripts/benchmark-cockpit.py) with a synthetic `--fixture-home` or `--archive` for other timing runs. Never point a fixture writer or a release test at an operator’s real history.
