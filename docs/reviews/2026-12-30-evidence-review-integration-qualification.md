# Agenturm evidence-backed review integration qualification (ER-12)

**Date:** 2026-12-30  
**Beads ticket:** `agenturm-1jr.12` (ER-12)  
**Qualification base commit:** `c9c1c5ad4300def452e8699e9f3c32f65abbd622`  
**Host:** Linux x86_64 (local only) · **Toolchain:** rustc/cargo 1.100.0, Python 3.12.3, uv 0.13.9, pyte 0.8.2 (offline cache)  
**Evidence scope:** synthetic metadata fixtures only. No real operator database, native provider transcript, personal path, credential, model payload, network resource, remote CI, or published artifact was read or used.

## Status

| Gate | Result |
| --- | --- |
| Required local build, format, clippy and workspace tests | **PASS** |
| Focused contract and configured-plugin tests | **PASS** |
| Synthetic PTY stories at 60×18, 80×24, 120×30 in normal and monochrome modes | **PASS** |
| Operator-facing release / default Agents replacement | **BLOCKED** — orchestrator-owned shared wiring remains open (see Open issues) |
| Native macOS, live-provider, live-terminal and human qualification | **NOT RUN** |
| Public or remote side effects | **NONE** |

All required local checks passed on this qualification branch. Release remains
explicitly blocked by the shared-entrypoint wiring items below and by the unrun
native, live-provider and human gates. Automated PTY results are not human
results, and synthetic-only capability cells are never live-qualified.

## Environment and build

The qualification used an isolated Cargo target directory so concurrent worker
artifacts could not affect the result. All workspace binaries were built before
the test run, including `agenturm`, `agenturm-plugin-host`, the bundled adapters
(`agenturm-claude-harness`, `agenturm-codex-harness`, `agenturm-kiro-harness`,
`agenturm-opencode-harness`, `agenturm-pi-harness`), the configured synthetic
adapter `agenturm-sample-harness`, and the configured synthetic extension
`agenturm-prompt-signals-extension`.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR=<isolated> CARGO_NET_OFFLINE=true cargo build --workspace --bins --locked --offline` | **PASS** |
| `cargo fmt --all -- --check` | **PASS** |
| `CARGO_TARGET_DIR=<isolated> CARGO_NET_OFFLINE=true cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | **PASS** |
| `CARGO_TARGET_DIR=<isolated> CARGO_NET_OFFLINE=true cargo test --workspace --locked --offline` | **PASS** — 2676 passed, 0 failed, 30 ignored across 163 test groups/doc-test groups |
| `cargo test --offline --locked -p agenturm-prompt-signals-fixture --test artifact_revision --test capability_report --test decision_journeys --test evidence_contracts --test host_compatibility` | **PASS** — 25 passed, 0 failed, 0 ignored |
| `python3 -B scripts/usability/decision_journeys.py --fixtures-only` | **PASS** — 11 journeys, 55 wrong decisions rejected, 6 injected failing controls rejected |
| `UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B scripts/usability/decision_journeys.py --bin-dir <isolated>/debug` | **PASS** — all 11 journeys verified |
| `UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B scripts/usability/er12_pty_matrix.py --bin-dir <isolated>/debug` | **PASS** — 48 sessions: 8 stories × 3 sizes × 2 modes |
| `CARGO_TARGET_DIR=<isolated> CARGO_NET_OFFLINE=true cargo test --workspace --locked --offline -- --ignored --list` | **Listed 30 ignored tests**; none run |

The focused contract run passed these targets: `artifact_revision` (2),
`capability_report` (2), `decision_journeys` (8), `evidence_contracts` (12),
`host_compatibility` (1). The new ER-12 integration targets passed inside the
workspace run: `crates/applications/agenturm-app/tests/evidence_qualification.rs`
(8 tests) and `crates/applications/agenturm-ui/tests/evidence_inbox_qualification.rs`
(4 tests).

**Concurrency note:** an earlier workspace test run overlapped with the PTY
matrix and hit one transient `collector writer lease unavailable: writer lease
is already held by another process` failure in the existing
`storage_cli::v2_f03_tests::v2_f03_saved_preferences_are_separate_and_override_preset_rules_hold`
test. The test passed alone and the clean sequential workspace rerun above
passed 2676/0/30. No production code was changed for this transient.

## Requirement verification

| ER-12 requirement | Independent verification performed | Result and honest limit |
| --- | --- | --- |
| Build `agenturm`, plugin host, bundled adapters and configured synthetic adapter | Workspace `--bins` build; `configured_synthetic_extension_runs_through_the_process_boundary`; configured sample-harness collect through plugin host; configured Pi collection; configured capability descriptor registration | **PASS** for local synthetic configured path; no live provider installation was probed |
| Pending response, running, completed/stale | `exception_reduction_keeps_pending_running_stale_worker_and_partial_collection_distinct`; public inbox queue/action render test; PTY completed-parent and review-chronology stories in all 6 size/mode combinations | **PASS** for reducer and inbox module; shared Home/opt-in inbox route is not wired (see Open issues) |
| Exact-revision pass | Configured `agenturm-sample-harness` collect → `agenturm review --format json/html/markdown` reports `passed_for_recorded_revision`, `current_worktree_verified: false`, exact `rust-sample:check-1` link; PTY exact-pass story shows the recorded pass with no failure or current-worktree claim | **PASS** for retained-evidence semantics; receipt does not attest the present checkout or independent verification |
| Worker isolation | Reused-turn worker cases in `revision_verification_isolates_workers_revisions_and_acknowledgement` and both inbox tests; PTY worker/parent stories at all 6 combinations; worker never receives a verified live route | **PASS**; sibling worker evidence never merged |
| 500+ newer records | PTY `older_page` story retains 510 newer non-failures across all 6 size/mode combinations; ER-06 `many_newer_non_failures` journey also passed | **PASS** for bounded retained evidence, not a complete-history claim |
| Partial collection | Partial `CaptureCoverage` (page/collection truncation, `CollectorDelayed`, unsupported class distinct from zero) in reducer and inbox tests; PTY saved-vs-collected delayed story at all 6 combinations; ER-03/ER-10 lane unit tests executed in the workspace run | **PASS** for state distinctions; diagnostics presenter has no shared CLI/workspace entrypoint yet |
| Native return | Public `WorkflowResume` copy-only/worker/invalid-session/stale tests; inbox route states verified live, vanished copy fallback, worker unsupported; ER-05 route/terminal unit tests executed; ER-06 vanished-target story | **PASS** for typed/module semantics; no synthetic or live tmux target was created and live native return is unrun |
| Export privacy | Configured Pi fixture with private canary in prompt/command output/edit text: `query` and exported review JSON/Markdown/HTML omit canary, raw path and raw command; no current-worktree claim; 0700 directory / 0600 files; no-overwrite preserved; content grant read/revoke boundary checked | **PASS**; synthetic canary only, no real private data |
| Old payload compatibility | `legacy_payloads_and_capability_descriptors_stay_compatible_and_bounded` deserializes legacy `WorkSummary` and `ObservationBatch`, decodes through `ObservationV1Decoder`, round-trips, and rejects unknown fields without echoing private sentinels | **PASS** |
| Replay | Configured collection rerun leaves 2 observations unchanged; store replay is idempotent (`inserted: 0`, `replay: true`); correction revision wins while earlier revisions remain retained; invalid metadata rejected without advancing cursor | **PASS** |
| Revocation | CLI `content grant` then `content revoke` on configured Pi source toggles enabled grant 1 → 0; store `revoke_bound_content` denies stale grant; reading/exporting never creates a grant | **PASS**; no grant widening added |
| No cross-source/session/worker/revision leakage | PTY same-title 3-source shared-session story at all 6 combinations; exact worker/revision isolation tests; wrong-revision check stays `revision_or_coverage_unknown`; approval acknowledgement never changes verdict and goes stale on snapshot/artifact change; raw IDs stay behind `#` references | **PASS** |
| Privacy canary and no grants | Every PTY session asserts the canary is absent; Rust tests assert canary absent from candidates, receipts, JSON/HTML/Markdown and inbox renders; saved snapshot stays unchanged before explicit collection | **PASS** |
| Evidence semantics | Reviewer acknowledgement separate from evidence status; unsupported/metadata-only/unavailable/stale/inferred/withheld distinct; no wall-clock inference; no current-worktree or independent-verification claim | **PASS** |

## PTY matrix detail

Both PTY suites used disposable synthetic archives, the configured adapter path,
fixed timestamps and no wall-clock sleeps. Monochrome sessions set `NO_COLOR=1`
and the PTY driver rejected any painted color cell on every wait.

- Existing ER-06 `decision_journeys.py`: all 11 journeys verified
  (`same_title_three_sources`, `worker_turn_reuse`,
  `many_newer_non_failures`, `fail_pass_later_edit`,
  `exact_same_revision_pass`, `completed_parent_failed_worker`,
  `permission_denied`, `metadata_only`, `delayed_collector`,
  `vanished_native_target`, `late_read_a_to_b`).
- New ER-12 `er12_pty_matrix.py`: all 8 stories × 6 combinations passed:
  `same_title`, `workers_and_parent`, `older_page`, `review_chronology`,
  `exact_pass`, `metadata_only`, `delayed_collector`, `late_read`.

The `vanished_native_target` story is fixture-level route contract only; no
tmux or native terminal target was created.

## Unrun and not-qualified cases

| Case | Status |
| --- | --- |
| Native macOS app, terminal rendering/PTY matrix, menu bar, launchd service, Apple Silicon filesystem lease behavior | **Not run** — Linux host only |
| Live provider installations/transcripts for Claude Code, Codex, Kiro, OpenCode and Pi | **Not run** — capability matrix keeps `live-qualified` at 0 cells |
| Live native-return/tmux target verification and remote broker/live receiver routes | **Not run** — typed route states and synthetic vanished target only |
| Human operator review `docs/usability/cockpit-human-review.md` and ER-13 pilot | **Not run** — 0 participants, 0 timings; automated PTY is not human evidence |
| Remote CI, publication, packaging, signing/notarization | **Not run** by local-only guardrail |
| 30 ignored Rust tests | **Not run** — archive/disk qualification runners (`v2_d08r_*`, `v2_d14_*`, `v2_d12t_full`, `v2_d12u_full`, `c10_disk_qualification_runner`, `c10_hybrid_evaluation_runner`, `d08_archive_qualification_runner`), configured cockpit release stories (`configured_cockpit::*`), benchmarks (`reference_cockpit_under_ingest`, `benchmark_history_pages`, `benchmark_million_observation_roster`, `benchmark_batched_max_sequence_roster`, `benchmark_matched_*`, `benchmark_idle_poll_large_committed_prefix`, `live_fixture_receipt_to_visible_roster_latency`, `observability_demo::*`), child probes (`v2_d13_*`, `v2_d08r_*`), and `write_manual_native_gui_fixture` |

## Open issues (release blockers)

1. **ER-09 evidence inbox is not wired into the shared Home/opt-in route.**
   `agenturm_ui::evidence_inbox` is exported and its public API/render tests pass,
   but `workspace.rs`, `workbench.rs`, `keymap.rs` and `help.rs` contain no
   reference to it. Orchestrator-owned changes are required to build an
   `InboxCatalog` from safe labels, map ER-05 route states, forward keys, and
   wire detail refresh/action handling. Until then an operator cannot reach the
   inbox in the cockpit.
2. **ER-10 capture diagnostics has no shared CLI/workspace entrypoint.**
   `agenturm_app::capture_diagnostics` is exported, but its projection/presenter
   builders are `pub(crate)` and `session_evidence::capture_quality` is
   `pub(crate)`; no command or view calls them. The lane unit tests pass in the
   workspace run and partial-collection states are verified through fixtures and
   reducers, but the operator-facing diagnostics path remains unwired.
3. **Known base Agents ordinary-view gap.** Per the ER-06 fixture README, the
   existing Agents wide selected-task preview still shows raw worker/turn
   identifiers for worker/parent stories; the new opt-in inbox module hides
   them behind `#`. Default Agents behavior remains intentionally unchanged
   until acceptance and human evidence justify a switch.
4. **Test prerequisite.** The new integration tests require the workspace
   binaries built in the same target directory (as required by the ticket);
   they fail with a clear missing-binary message if only `cargo test` is run in
   a clean target without building the bins first.
5. **Native/live/human gates remain open.** No automated result here closes the
   native macOS, live-provider, live-terminal or human operator gates.

## Evidence semantics introduced and not proved

The qualified labels describe retained evidence only:

- `passed_for_recorded_revision` / `failed_for_recorded_revision` mean an
  explicitly recorded check is linked to the same recorded artifact revision for
  the exact source/session/worker/turn scope.
- `passed_before_later_change` is chronological evidence, never exact revision
  proof.
- `no_applicable_check_recorded` and `revision_or_coverage_unknown` stay
  distinct from failure and success.
- `unsupported`, `metadata_only`, `unavailable`, `partial`, `inferred_from_scope`,
  `withheld` and `unknown` stay distinct; unsupported is not zero or missing.
- Reviewer acknowledgement is a separate marker and never changes verification.

None of these results prove that the present checkout passes, provide
independent attestation, certify a release, prove complete history, or turn
synthetic capability cells into live qualification.

## Compatibility, privacy and resources

- All new tests and fixtures are synthetic; no operator history, native
  transcript, secret, real path or model payload was read.
- No production code, manifest, lockfile, storage schema/migration, shared UI
  shell or baseline report was edited by ER-12.
- No new private content capture, no widened grant, and no remote/public
  side effect was introduced. The only content grant exercised was synthetic
  and explicitly revoked.
- Scratch archives were disposable and removed. The isolated Cargo target
  directory used for qualification was removed after the run; shared user
  files and the integration worktree were not touched.
