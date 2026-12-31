# Decision-first Home local candidate validation (F1)

**Report date:** 2026-12-30  
**Ticket:** `agenturm-8gr.32` (F1 · Freeze and validate local candidate)  
**Base:** `9d65937daff73dcfde59098bef606e9613b1aa3f` (evidence-review-orchestrator)  
**Validated candidate SHA:** `c0471b5787b8ed571958671ea87e66ae04cf15c2`  
**Integration branch:** `decision-home/agenturm-8gr` (local only; worktree `/home/abhishekash/abhi-codes/agentic/agenturm-decision-home/wt-integration`)  
**Scope:** Local candidate qualification on Linux. No push, PR, remote action, release, main merge, website/profile edit, or manual/later-gate dispatch was performed. This report is committed as a docs-only follow-up after the validated product/test SHA.

## Status at a glance

| Area | Result | Evidence |
| --- | --- | --- |
| Formatting and lint | **PASS** | `cargo fmt --all -- --check`; workspace `cargo clippy --all-targets --locked -- -D warnings` |
| Locked workspace tests | **PASS** | `cargo test --workspace --locked` with runtime binaries present: **2915 passed, 0 failed, 30 ignored**; 6 ignored real-PTY tests rerun separately and passed |
| E1 terminal journeys and recovery | **PASS** | `decision_acceptance.py` at `c0471b57`: **132/132** rows, 0 failed; required gates all 0 |
| E2 privacy and extension boundaries | **PASS** | `decision_boundaries` 9/9; R1 `decision_artifact_identity` 10/10; focused limits listed below |
| E3 performance / responsiveness | **OUTSTANDING GATE — FAIL** | All eight startup/RSS regression metrics fail; hidden background refresh and stale decision view also fail; **release disposition BLOCKED** |
| E4 user guide and rollback docs | **PASS** | README/docs Markdown + self-contained HTML; relative links resolve; synthetic examples; candidate keys verified |
| E5 operator trial kit | **PASS (wiring only)** | `decision_trial.py self-check` and disposable smoke pass; synthetic only; **no participant results** |
| R2 compatibility drift check | **PASS** | `decision_compatibility.py --check`; 0 live-qualified cells; descriptor inputs unchanged from R2 base |
| Human/live gates (F2, F3) | **NOT RUN** | Manual tickets `agenturm-8gr.33` and `agenturm-8gr.34` remain open and untouched |
| Later follow-ons (P1–P4) | **UNTOUCHED** | `agenturm-8gr.35`–`.37`, `.41` remain open; epic remains open |

**Release disposition:** this is a **local candidate only**. Do not describe it as ready for release, expansion, or productivity benefit. E3's pre-registered startup/RSS gate fails on all eight metrics and its background-refresh/stale-view blocker is unresolved; F2/F3 human and native evidence is absent, and R2 still reports **0 live-qualified** cells.

## Automated blockers and outstanding gates

These are not hidden or waived:

1. **Startup/RSS regression (E3, pre-registered gate FAIL).** On matched small/large release builds (baseline `9d65937d` vs candidate `b744c61f`), all eight comparable metrics fail the <=10% regression budget:

   | Metric | Baseline | Candidate | Delta |
   | --- | ---: | ---: | ---: |
   | Small cold startup p50 | 15.56 ms | 207.53 ms | **+1233.5%** |
   | Small warm startup p95 | 15.38 ms | 129.10 ms | **+739.5%** |
   | Small cold RSS p50 | 15.49 MiB | 23.23 MiB | **+50.0%** |
   | Small warm RSS p95 | 15.92 MiB | 23.39 MiB | **+46.9%** |
   | Large cold startup p50 | 21.75 ms | 1739.36 ms | **+7896.7%** |
   | Large warm startup p95 | 23.90 ms | 372.49 ms | **+1458.8%** |
   | Large cold RSS p50 | 14.18 MiB | 39.32 MiB | **+177.3%** |
   | Large warm RSS p95 | 17.37 MiB | 39.83 MiB | **+129.3%** |

   The scroll p95 (<100 ms) and zero input-thread non-terminal reads gates **pass**; paused-collector isolation also passes. Full method, raw summaries, bootstrap CIs, and limitations are in [decision-performance.md](decision-performance.md) ([offline HTML](decision-performance.html)).

   **Failing path filed by E3:** default startup `workspace.rs` → `app/lib.rs` → `decision_page.rs::load_decision_page` performs up to 24 sequential per-session observation reads × 500 rows plus enrichment before the first selectable row (`decision_page.rs` `read_session_observations` path), rather than publishing a progressive/bounded summary first. Startup logical reads rose to 16.04 MiB small / 79.25 MiB large. Resolution requires progressive first-row rendering and/or replacing sequential per-session reads with a bounded summary/index projection or lazy per-owner read, then remeasuring against pinned baseline.

2. **Background roster refresh storm / stale decision Home (E3, proposed gates FAIL).** While decision Home is active, the history watcher's roster wake still requests a full `Sessions(None)` roster refresh; `finish_refresh` applies it only to `self.agents` and never to decision Home, while decision Home refreshes only on explicit `R`. E3 measured hidden idle archive reads of `211,369 B/s` small / `572,628 B/s` large and `1.43 MB/s` during a paused-collector large window, plus `+2` FDs, versus near-zero baseline reads; code paths are `workspace.rs` `refresh_roster_if_due` / `finish_refresh` / `DecisionHome` request handling, and `DecisionLoader` remains unused dead code. Resolution requires suppressing roster refresh while decision Home is active and/or routing a generation-fenced wake into decision Home, then removing or wiring `DecisionLoader`.

3. **Stock B8 workload parity for usage-only history.** The stock `decision_load.py` adapter emits only usage observations; candidate decision Home then renders a capture-attention banner with no selectable decision row, so stock `wait_roster` times out. E3 used an identical decision-bearing lifecycle-at-end adapter for both builds and disclosed the wrapper change in full; bringing stock B8 to candidate parity (or making collection-attention items selectable) remains a follow-up blocker for the harness boundary.

**Measurement-to-final reconciliation:** E3 measured release binaries built at D2 `b744c61f`. The validated final SHA `c0471b57` includes only post-D2 changes in formatting, clippy cleanup, docs/scripts/tests, classic-fallback privacy gating (the privacy strip now stays scoped to the decision-first shell so classic PTY expectations remain intact), the bookmark sidecar busy timeout, and E1/E5 tooling; the default decision-Home startup path and its load pattern are unchanged. E3's blocking findings therefore remain applicable, and no performance improvement at `c0471b57` is claimed. Automated acceptance and workspace tests were rerun at `c0471b57`; performance numbers were not re-collected on a new release build.

## Human and live qualification gaps

- **F2 real blinded developer pilot (`agenturm-8gr.33`) — not run.** No participants, recruiting, diary entries, comparison scorecards, or productivity/speed claims exist. E5 only prepared a synthetic trial kit.
- **F3 native return on supported systems (`agenturm-8gr.34`) — not run.** No native macOS/Windows terminal, pasteboard/OSC backend, real provider handoff, or live route verification was performed. Saved-history routes remain explicitly read-only fallback; no native command is auto-executed.
- **R2 live qualification remains zero.** The bundled and configured descriptors report 6 providers / 78 cells with **0 live-qualified**, 48 synthetic-only, 15 unsupported, 15 unknown; release `0.3.32` (`rust-v0.3.32` @ `534cfb61`) remains 63 unknown. Kiro native permission capture remains unrun (`unknown`); no fixture was promoted to live support.
- **Scope limits unchanged:** evaluation imports only, structural OTLP inspection only, no automatic instrumentation, experiment execution, CI substitute, or productivity guarantee. Native prompt reading on Linux/macOS remains independent of tool grants; revocation blocks tool payload kinds without erasing native logs/history; retention is logical deletion and not guaranteed secure erasure; exports are not redacted.

## What the candidate contains

The decision-first Home is now the local default and surfaces **who needs me**, **what changed**, and **what should I check** from retained evidence, with:

- typed reuse of ER evidence contracts, exception candidates, revision verification, capture quality, workflow route, and evidence inbox;
- exact owner identity `(source, session, worker)` without title joins; separate lifecycle, verification, capture, coverage, stale/unknown/withheld states; no false green or duplicate failure counts;
- one-action `Enter` review chronology, `#` technical provenance behind the receipt, recovery grouping, and `Esc`/resize selection restoration;
- durable local review state in additive SQLite sidecar files (`<history>.decision_bookmarks.sqlite` and visit state) with monotonic cursors, bounded retention, read-only/damaged fail-closed state, and no observation-archive mutation;
- first-use privacy strip and `i` details scoped to the decision-first shell, export preview/refusal/no-overwrite guidance, and history/visits outside-history change summary;
- optional local tracing setup deferred until after useful Home content/status; explicit `--db` saved-history mode; classic escape hatch `AGENTURM_CLASSIC_HOME=1`; legacy opt-in `AGENTURM_EVIDENCE_INBOX=1`; remote/broker callers keep classic limited reader; existing permissions and no additional capture or command execution;
- updated README/user guide and rollback steps, R2 compatibility matrix, E3 performance report, and E5 synthetic trial kit.

## Validation evidence at `c0471b57`

### Build, format, lint, workspace tests

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

- Formatting: exit 0.
- Clippy (`-D warnings`): exit 0.
- Workspace tests: **2915 passed, 0 failed, 30 ignored** (log `/tmp/opencode/f1-workspace-test.log`). The run had the workspace runtime binaries built under the external target directory and the synthetic standalone fixture on `AGENTURM_RUNTIME_PLUGIN_HOST` / `AGENTURM_RUNTIME_*_ADAPTER` / `AGENTURM_RUNTIME_STANDALONE_ADAPTER` / `AGENTURM_TEST_PYTHON` (the same configured-collection runtime setup used by CI), so env-gated prompt/process tests ran rather than silently skipping. `agenturm 0.3.32`; candidate binary SHA-256 recorded in the E1 archive `61f165137791887abbb923d51a56e945a043b72022330c7fd501d86481ffe467` (acceptance JSON), plugin-host `bfb2105b906997f26dad60b76f6d119db942901d7e95afe9b32a96ed133b4beb`.
- 6 ignored real-PTY tests were rerun explicitly and all passed: `attention` release/degraded/lifecycle (3/3) and `configured_collection` standalone/first-live/saved-agents (3/3).
- 30 ignored entries remain in the workspace log: 6 are the explicit PTY tests above; the other 24 are opt-in benchmarks, full qualification/disk runners, child-process probes, and the manual macOS GUI fixture (e.g. `live_fixture_receipt_to_visible_roster_latency`, `reference_cockpit_under_ingest`, `write_manual_native_gui_fixture`). None were counted as passes.

### E1 terminal journeys and recovery (final rerun)

```sh
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_acceptance.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
  --expected-sha c0471b5787b8ed571958671ea87e66ae04cf15c2 \
  --output-json /tmp/opencode/f1-decision-acceptance.json \
  --output-md /tmp/opencode/f1-decision-acceptance.md
```

- **132/132 rows passed, 0 failed**: decision Home journey matrix 42/42 (7 scenarios × 3 sizes × 2 modes), classic baseline control 12/12 under `AGENTURM_CLASSIC_HOME=1`, ER-12 cockpit regression 54/54 under classic fallback, acceptance routes 24/24 across all sizes/modes.
- Required gates all **0**: `wrong_owner_jumps`, `false_verified_outcomes`, `broken_back`, `hidden_verification_gaps`, `raw_id_leaks_in_ordinary_views`; observed `broken_chronology`, `broken_recovery`, `broken_prompt_path`, `broken_failure_path`, `broken_return_path`, `unexpected_state_mutation` also 0; `gate_status: PASS`.
- Evidence class is **automated synthetic PTY harness only** (`is_human_result: false`, `is_live_qualified: false`, `participants: 0`, `live_qualified_cells: 0`). Worktree clean at pinned SHA; binary/version checked. The tracked E1 archive ([`scripts/usability/decision_acceptance.json`](../../scripts/usability/decision_acceptance.json) and `.md`) remains pinned to D2 `b744c61f`; the final rerun archive is kept outside the repository as raw evidence.
- E1 harness self-checks pass (`decision_journeys_home.py --self-check`; fixture validator previously 11 journeys, 55 wrong decisions rejected, 6 failing controls rejected, 11 decision_home scenarios).

### E2 privacy and extension compatibility

- `cargo test --locked -p agenturm-app --test decision_boundaries -- --nocapture`: **9/9 passed** — configured synthetic provider registration, legacy archive readability, cross-source reused IDs, restricted/revoked/expired records, unsupported remote capability, canary privacy across terminal/clipboard/diagnostics/exports, R1 replay, R3 native prompt access after revocation independent of tool grants, export preview/refusal/no-overwrite.
- `cargo test --locked -p agenturm-app --test decision_artifact_identity -- --nocapture`: **10/10 passed** (R1 exact revision/link/unknown behavior through integrated candidate).
- Worker-reported untested E2 modes remain explicit: external configured **process** collection via `agenturm collect` was not exercised inside `decision_boundaries` (other workspace process-boundary tests ran), nor real provider binaries/transcripts, PTY/crossterm native pasteboard/OSC backends, live remote broker HTTP auth/transport, scheduled retention/time-expiry (no timed grant path), physical legacy schema-35 SQLite archive, or non-Linux/macOS platforms.

### E3 responsiveness report

[decision-performance.md](decision-performance.md) ([offline HTML](decision-performance.html)) records the full method, matched fixture digests, raw summaries/CIs, blockers, and limitations. Its explicit status is **OUTSTANDING GATE — FAIL** and **Release decision: BLOCKED**; scroll p95 passes (candidate max 12.44 ms small / 3.22 ms large vs <100 ms gate), input-thread non-terminal reads = 0, paused-collector isolation passes. Startup/RSS failures and hidden idle/paused reads are summarized above.

### E4 docs and E5 trial kit

- E4 delivered `README.md`/`README.html` and `docs/usage.md`/`docs/usage.html`: self-contained responsive light/dark HTML, no external script/link/image assets, relative links resolve; worker ran 33/33 synthetic PTY assertions against the candidate for documented keys, saved mode, classic/legacy switches, privacy details, while-away actions, tracing deferral, and help. Remote/broker classic behavior was verified from the candidate code path, not a live remote server.
- E5 delivered [`scripts/usability/decision_trial.py`](../../scripts/usability/decision_trial.py): `self-check` PASS and disposable smoke PASS (P1–P6, 18 matched synthetic forms, 21 datasets, separate answer key, baseline stub/candidate PTY/tmux launch, marker-limited cleanup, canary absent, no participant results/raw prompts/output collected). It is synthetic preparation only; **not run as a human trial**.

### R2 compatibility reconciliation

```sh
python3 -B scripts/usability/decision_compatibility.py --check
```

Drift check passes and committed compatibility docs match generator output. The R2 matrix is generated from registered descriptors and synthetic fixtures at pinned baseline `9d65937d`; the decision-home candidate diff does **not** modify `crates/plugins/harnesses`, `crates/test-support/fixtures/capability_report`, or `crates/test-support/fixtures/opencode` (descriptor input diff is empty), so its offline conclusions reconcile to the final candidate: **0 live-qualified** cells, 8 unsupported, 55 unknown candidate cells; release `0.3.32` has 63 unknown; Kiro permissions remain unknown/unrun. Synthetic fixtures are never live qualification.

### Classic and legacy compatibility regression proof

- Final ignored real-PTY tests above cover classic Observability/Attention stories, classic first-launch tracing, saved-history open under an older writer, and standalone configured cockpit.
- Classic CI scripts were rerun against the final candidate: `audit.py --check-fixed`, `filters.py`, `roster_names.py --fixture-adapter ...`, and `failure_stories.py --story recovered` all exited 0 (see `/tmp/opencode/f1-*.log`). Classic-only PTY suites now set `AGENTURM_CLASSIC_HOME=1` explicitly instead of relying on the old default; the default decision-first Home is covered by the 132-row final acceptance run.

### Failures found and resolved during integration

No failures remain at `c0471b57`. During integration, the following were found and fixed rather than hidden:

- Existing classic PTY tests (`attention.rs`, `configured_collection/cockpit.rs`, `configured_collection.rs`, `macos_terminal_workflows.rs`, `prompt_content.rs`, `v2_compatibility.rs`, `persistent_collection.rs`) expected the old default Agents flow; they now opt into the preserved classic path explicitly, and the privacy strip is scoped to the decision-first shell so classic footers/hints are unchanged. New default Home behavior is covered by E1/C7 and decision tests.
- E2's new boundary test needed a clippy cleanup (`needless_option_as_deref`).
- `DecisionBookmarks` concurrent writers could hit SQLite `DatabaseBusy` under heavy load; the sidecar busy timeout was raised from 500 ms to 5 s and the concurrency tests passed repeatedly.
- Missing prebuilt synthetic binaries caused `evidence_qualification` to miss during one intermediate run; binaries were built and the full final workspace suite passes.

## Before/after and scoped diff

- **Base → validated candidate:** `9d65937d` → `c0471b57`, 83 files changed (before this report), all under `crates/`, `docs/`, `scripts/`, and README; no website/profile changes and no provider capability descriptor changes. Grouped diff: app src 11 files (+15224/-103), app tests 11 (+3975/-13), UI src 22 (+18409/-138), core kernel 5 (+7832/-0), storage 2 (+1544/-0), fixtures 9 (+19935/-0), scripts 13 (+18764/-10), docs 8 (+4042/-92), README 2 (+297/-26). `git diff --check` clean; pickaxe/source descriptors unchanged; main checkout at `a9c75890` untouched with its pre-existing untracked files preserved.
- **Behavior before/after:** base opened classic Agents by default with optional evidence inbox and classic routes; candidate opens decision-first Home by default while retaining explicit classic (`AGENTURM_CLASSIC_HOME=1`), legacy opt-in (`AGENTURM_EVIDENCE_INBOX=1`), saved DB mode, remote classic limit, existing permissions and old archive readability. E1 shows the reference journey and wrong-revision/recovery/return/failure/chronology paths without raw IDs; E3 quantifies the startup/RSS/background-refresh regressions above; R2 shows candidate descriptor coverage with zero live-qualified cells.
- **Branches/worktrees:** integration branch `decision-home/agenturm-8gr` at validated product SHA `c0471b57` (plus this docs-only F1 report commit) in `wt-integration`; worker branches `decision-home/8gr-1-a1` through `decision-home/8gr-40-r3` and their `workers/wt-8gr-*` worktrees remain local and preserved. No push/PR/remote/release/main merge occurred. All 34 prior build tickets were integrated and closed; F1 closes after this report commit; manual/later tickets and epic stay open.

## Launch, rollback, and privacy-safe operation

Candidate is available from the validated integration worktree:

```sh
cd /home/abhishekash/abhi-codes/agentic/agenturm-decision-home/wt-integration
# validated binary retained at the external target directory:
/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm --version
/tmp/opencode/agenturm-8gr-target-integration/debug/agenturm cockpit --db ./history.sqlite

# or build in the worktree with the repository Cargo wrapper/target:
cargo build --locked -p agenturm-app --bin agenturm
./target/debug/agenturm --version
```

- **Default local Home:** `agenturm` (live managed history) or `agenturm cockpit --db ./history.sqlite` (explicit saved history; saved-only status, no live discovery/tracing offer).
- **Classic fallback:** `AGENTURM_CLASSIC_HOME=1 agenturm`; unset restores decision-first Home next launch. **Legacy opt-in:** `AGENTURM_EVIDENCE_INBOX=1 agenturm cockpit --db ./history.sqlite` (takes startup precedence over decision Home; raw IDs stay behind `#`). **Remote/broker:** keeps classic Agents limited reader; decision Home is not the remote default.
- **Rollback:** unset `AGENTURM_CLASSIC_HOME` or launch the previous binary against the same history; no schema migration is required. Review state sidecars are additive files beside the history and are left in place to preserve reviewed baselines; exports/reviews do not mutate observations. Read-only/damaged sidecars fail closed with a notice. Privacy details explain grant/deny/revoke/preview, native prompt reading independence, retention cleanup, logical deletion caveat, and export preview/no-overwrite; use `x` preview before exporting and remember exports may contain sensitive recorded text.
- **Operational limits:** opening Home does not collect, grant, probe a live route, or execute commands; saved history never verifies present worktrees; no release recommendation follows from synthetic PTY speed. F2/F3 remain the required next evidence gates.

## Open gates and next steps

1. Resolve E3 startup/RSS read amplification and background-refresh/stale-view blockers; then rebuild release binaries and rerun the pre-registered B8 comparisons without changing budgets. No responsiveness/release claim should be made until those gates pass or an explicit validated exception exists.
2. Decide/fix stock B8 adapter parity for usage-only histories (selectable collection-attention rows or decision-bearing fixtures) so the stock harness measures candidate Home.
3. F2 (`agenturm-8gr.33`) real blinded developer pilot and F3 (`agenturm-8gr.34`) native return verification remain manual/unrun; F2/F3 require real evidence, participant coding, and native platform checks. Do not close the epic or dispatch manual/later gates from this report.
4. P1–P4 (`agenturm-8gr.35`, `.36`, `.37`, `.41`) are separate follow-on scope and remain untouched.

## References

- [E3 responsiveness report](decision-performance.md) · [offline HTML](decision-performance.html)
- [R2 runtime compatibility matrix](decision-compatibility.md) · [offline HTML](decision-compatibility.html)
- [Usage guide](../usage.md) · [offline HTML](../usage.html) · [README](../../README.md) · [offline HTML](../../README.html)
- [Blinded decision trial protocol](../usability/decision-trial.md) · [offline HTML](../usability/decision-trial.html)
- [Privacy and capture boundaries](../privacy.md) · [Local prompt history](../default-prompt-history.html)
- E1 acceptance archive: [`scripts/usability/decision_acceptance.json`](../../scripts/usability/decision_acceptance.json), [`.md`](../../scripts/usability/decision_acceptance.md)
- E5 kit: [`scripts/usability/decision_trial.py`](../../scripts/usability/decision_trial.py)
