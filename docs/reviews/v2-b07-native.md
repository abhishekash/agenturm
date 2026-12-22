# Native macOS Apple Silicon B07 PTY and terminal-restoration qualification (BLOCKED)

22 December 2026 · branch `v2/b07native` · base `2a9af1cabb5fd524985c44841bca1ebf5b55a439` · workflow/script commit `36683f07f4ed55d2adb6af9fc2e6fdfdbfb3bf21` (tree `6de2f43b93d74a4d78bcdb0fbe3c87ecc533d773`) · PR [#654](https://github.com/abhishekash/agenturm/pull/654) · **Native macOS evidence: BLOCKED** · synthetic isolated temporary homes only

[Self-contained HTML](v2-b07-native.html) · Workflow: `.github/workflows/native-macos-b07.yml` (`Native macOS B07 qualification`) · Script: `scripts/qualify-native-macos.sh` · Existing future-ticket B07 tests: `crates/applications/agenturm-app/tests/storage_v2_immediate.rs`, `crates/applications/agenturm-app/tests/macos_terminal_workflows.rs`

> **Qualification: BLOCKED — no native macOS (Darwin/arm64) execution or evidence was obtained.**
> The new qualification workflow was dispatched automatically by PR #654 on a GitHub-hosted `macos-15` Apple Silicon runner. The job never acquired a runner. It remained queued for 15 minutes and was cancelled by GitHub after multiple runner-acquisition attempts; it recorded zero steps, zero test counts, no logs, and no uploaded artifact. Linux local validation of workflow/script syntax is not native macOS evidence and is not reported as a pass for the B07 PTY/terminal-restoration tests.

## Gap reproduced at base

- `git grep -nE 'macos_terminal_workflows|storage_v2_immediate|v2_b07_' 2a9af1cabb5fd524985c44841bca1ebf5b55a439 -- .github/workflows` returned no matches. At the frozen base, no CI workflow built or ran the B07 storage tests, the macOS terminal/PTY workflow tests, or a native Apple Silicon qualification.
- `docs/reviews/v2-immediate.md` explicitly records that its B07 results are Linux x86_64 only and that native macOS execution of the B stack was not performed. Linux results cannot substitute for native macOS qualification.
- The repository has no self-hosted Actions runners: `gh api repos/abhishekash/agenturm/actions/runners` returned `{"runners":[],"total_count":0}` on 22 December 2026 at 19:07Z.

## Implemented native qualification

No production code, manifest, lockfile, plugin, or store contract was changed. The scoped additions are:

| Path | Purpose |
|---|---|
| `.github/workflows/native-macos-b07.yml` | New isolated GitHub Actions workflow `Native macOS B07 qualification`, job `native-macos-b07`, name `Qualify B07 storage and PTY terminal workflows on Apple Silicon`, `runs-on: macos-15`, 45-minute timeout. Triggers on `pull_request`, `push` to `main` for relevant paths, and `workflow_dispatch`; cancels superseded PR runs; uses read-only contents permission and pinned checkout/upload actions. |
| `scripts/qualify-native-macos.sh` | Reproducible qualification driver. Rejects anything except Darwin/arm64; requires a clean worktree and a new/empty output directory outside the repository; pins `rustc`/`cargo` 1.100.0; uses isolated temporary homes; builds the three runtime binaries; verifies arm64 slices; exports absolute runtime binary paths; runs the exact B07 and macOS PTY/terminal tests with `--nocapture`; parses pass/fail/ignored counts; fails on test-skip sentinels; hashes binaries and test executables; records OS, architecture, compiler, tool versions, commits, and environment; verifies the worktree stays clean. |
| `docs/reviews/v2-b07-native.md` and `docs/reviews/v2-b07-native.html` | This evidence/blocker record in Markdown and self-contained HTML. |

Workflow execution path when an Apple Silicon runner is available:

```bash
bash scripts/qualify-native-macos.sh "$RUNNER_TEMP/agenturm-b07-native"
```

The workflow installs Rust `1.100.0` (minimal profile) and `tmux` (via Homebrew only if `tmux` is absent), checks the runner is `Darwin`/`arm64`, runs the script with:

```bash
AGENTURM_B07_NATIVE_TARGET_DIR="$RUNNER_TEMP/agenturm-b07-native-target"
AGENTURM_B07_SOURCE_COMMIT="${PR_HEAD_SHA_OR_SHA}"
AGENTURM_B07_BASE_COMMIT="${PR_BASE_SHA_OR_SHA}"
```

Script commands and runtime environment (configured, **not executed natively because no runner was acquired**):

```bash
cargo build --locked --target-dir "$target_dir" \
  --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness

cargo test --locked --target-dir "$target_dir" \
  -p agenturm-app --test storage_v2_immediate v2_b07_ -- --nocapture

cargo test --locked --target-dir "$target_dir" \
  -p agenturm-app --test macos_terminal_workflows -- --nocapture

AGENTURM_RUNTIME_PLUGIN_HOST="$target_dir/debug/agenturm-plugin-host"
AGENTURM_RUNTIME_PI_ADAPTER="$target_dir/debug/agenturm-pi-harness"
TMPDIR="$work_dir/tmp"
CARGO_INCREMENTAL=0
CARGO_BUILD_JOBS=4
```

The script creates its own temporary root with `mktemp -d`, keeps the Cargo target directory outside the checkout, exports synthetic isolated `TMPDIR`, removes its work directory with a trap, and asserts that all binaries have `arm64` slices via `lipo -archs`. The workflow uploads `$RUNNER_TEMP/agenturm-b07-native/` as artifact `agenturm-b07-native-macos` with `if: always()` and `if-no-files-found: error`. No live Agenturm or provider histories are used; only synthetic test fixtures run.

The artifact schema (when the job eventually runs) contains `qualification.txt`, `environment.txt`, `os.txt`, `rustc-version.txt`, `cargo-version.txt`, `compiler-version.txt`, `xcode-version.txt`, `tmux.txt`, `build.log`, `b07-tests.log`, `macos-terminal-workflows.log`, and `binary-sha256.txt` (main binaries and test executables).

## Native run attempt and exact blocker

| Field | Observed value |
|---|---|
| Evidence status | **BLOCKED** — no native execution/evidence |
| Workflow run | `51141330161`, `Native macOS B07 qualification`, event `pull_request`, head SHA `36683f07f4ed55d2adb6af9fc2e6fdfdbfb3bf21`, run URL `https://github.com/abhishekash/agenturm/actions/runs/51141330161` |
| Run conclusion | `failure` (updated `2026-12-22T19:06:59Z`) |
| Job | `157937542942`, name `Qualify B07 storage and PTY terminal workflows on Apple Silicon`, URL `https://api.github.com/repos/abhishekash/agenturm/actions/jobs/157937542942` |
| Requested runner label | `macos-15` (GitHub-hosted Apple Silicon) |
| Job created/queued (`started_at`) | `2026-12-22T18:51:57Z` |
| Assigned runner | None (`runner_name` empty) |
| Steps executed | None (`steps: []`) |
| Job completion | `2026-12-22T19:06:58Z`, conclusion `cancelled` after 15 minutes 1 second |
| Failure annotation | `The job was not acquired by Runner of type hosted even after multiple attempts` |
| Notice annotation | `Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.` |
| Artifacts / logs / native counts | None uploaded; **0 observed steps, 0 observed test counts** |
| Self-hosted fallback | None registered (`actions/runners` returned `total_count: 0`, empty `runners`) |
| Corroborating hosted macOS capacity event | Prior `main` run `51138268855`, job `157929246525` (`Build native Apple Silicon candidate`), also cancelled around `2026-12-22T18:55:51Z` with the same runner-acquisition failure and capacity notice; sibling PR bundle job was queued at the same time. |

The failure is a GitHub-hosted runner acquisition failure and cancellation, not a test failure or a code verdict. No native artifact, OS version, compiler version, binary hash, or test count was captured.

## Expected test inventory and assertions (not observed results)

The following counts and skip guards are encoded in the qualification script from the current test declarations. They are **expected assertions if a native run starts**, not observed native evidence; they must be confirmed by an actual Darwin/arm64 artifact before changing this report from BLOCKED.

| Target | Expected counts when run | Tests / notes |
|---|---|---|
| `storage_v2_immediate` with filter `v2_b07_` | 4 passed, 0 failed, 0 ignored | `v2_b07_policy`, `v2_b07_preview`, `v2_b07_compact`, `v2_b07_compatibility` (the existing tests are cfg-gated to Linux/macOS; compaction stdout metrics are captured). |
| `macos_terminal_workflows` | 9 passed, 0 failed, 1 ignored | Active: `pty_named_session_prompt_focus_copy_attention_resize_and_cleanup`, `pty_prompt_list_open_dismiss_unicode_multiline_copy_and_resize_navigation`, `attention_desktop_delivers_once_and_reports_degraded_permission_without_leaks`, `headless_new_window_reports_recoverable_unavailable_without_private_content`, `tmux_new_window_opens_exactly_one_named_cockpit_window`, `pty_interrupt_during_launch_restores_terminal_and_reaps_child`, `external_signal_during_cockpit_restores_terminal_and_reaps_child`, `mac_launcher_handoff_reopens_exact_named_session_in_pty`, `mac_iterm_fallback_preserves_named_session_handoff`. Ignored: `write_manual_native_gui_fixture` (existing manual GUI fixture). |

The script fails closed if the `storage_v2_immediate` result is not exactly 4 passed / 0 failed / 0 ignored, if the `macos_terminal_workflows` result is not exactly 9 passed / 0 failed / 1 ignored, or if either skip sentinel appears: `skipping prompt-list PTY workflow: set AGENTURM_RUNTIME_PLUGIN_HOST and AGENTURM_RUNTIME_PI_ADAPTER to absolute built binaries` or `skipping tmux window workflow: tmux is not installed`.

## Validation actually run

| Command | Result |
|---|---|
| `bash -n scripts/qualify-native-macos.sh` | Passed (exit 0). |
| `python3 -c 'import pathlib, yaml; workflow = yaml.safe_load(pathlib.Path(".github/workflows/native-macos-b07.yml").read_text()); print(workflow["name"]); print(workflow["jobs"]["native-macos-b07"]["runs-on"])'` | YAML parsed; printed `Native macOS B07 qualification` and `macos-15`. |
| `bash scripts/qualify-native-macos.sh <new-absent-output-dir>` on Linux | Exited 2 at the Darwin/arm64 host guard; no output directory created (Linux host guard verified only; this was not a test run). |
| `git diff --check` | Passed (exit 0). |
| `command -v shellcheck` | `shellcheck` unavailable in the environment; not run. |
| GitHub Actions qualification run `51141330161` | Attempted; job queued 18:51:57Z–19:06:58Z and cancelled by GitHub without acquiring a runner. No native run. |

No Linux B07 or PTY test run is presented here as native qualification. No `cargo test` pass/fail counts are claimed for the new native run because no step ever started.

## Limitations and unresolved risks

- **Native evidence remains BLOCKED.** There is no Darwin/arm64 OS capture, compiler capture, binary SHA-256, test count, or test log from a native runner. PR #654 must not be treated as native-qualified or merged as if it were a native pass.
- **GitHub-hosted `macos-15` capacity is external.** The observed cancellation was due to hosted runner acquisition after multiple attempts, with an explicit GitHub notice of macOS arm64 capacity constraints. No self-hosted runner exists in the repository. Retrying later or provisioning a trusted self-hosted Apple Silicon runner is required; provisioning infrastructure would be a separate decision outside this ticket.
- **Script runtime behavior is statically validated, not executed on macOS.** Bash syntax, YAML parsing, host guard, and diff hygiene passed locally; macOS-specific tool execution (`lipo`, `shasum`, Homebrew `tmux` availability, isolated temp behavior on Darwin, and actual test counts) remains unverified until a runner starts.
- **Workflow toolchain/image drift.** `runs-on: macos-15` is a GitHub-hosted rolling image, and `tmux` is installed with Homebrew only when absent. The artifact records OS/Xcode/tmux versions when it runs; those will be required for acceptance.
- **Intentional coverage limits.** The pre-existing ignored manual GUI test `write_manual_native_gui_fixture` is not run by this automated job. Tests exercise synthetic isolated temporary homes, not live operator/provider histories. Compaction is not secure erasure.
- **Fail-closed inventory coupling.** The script asserts exact test counts and specific skip sentinels for the current test inventory; adding/removing tests later deliberately breaks qualification until the expected counts or checks are updated.

## Next action to unblock

When a hosted `macos-15` Apple Silicon runner is available (or an approved self-hosted Darwin/arm64 runner is configured), rerun workflow `Native macOS B07 qualification` for PR #654 (`workflow_dispatch` or a new PR event) and download artifact `agenturm-b07-native-macos`. Verify the artifact records Darwin/arm64, Rust/cargo 1.100.0, commit SHAs, binary hashes, 4/0/0 B07 results, 9/0/1 terminal-workflow results, no skip sentinels, and clean worktree; then replace this BLOCKED record with the observed native evidence, counts, and runner identity before claiming native qualification.

<footer>B07 follow-up native macOS qualification · Branch v2/b07native · Base 2a9af1cabb5fd524985c44841bca1ebf5b55a439 · Implementation commit 36683f07f4ed55d2adb6af9fc2e6fdfdbfb3bf21 · Native evidence BLOCKED (hosted macOS arm64 runner not acquired) · Synthetic temporary homes only.</footer>
