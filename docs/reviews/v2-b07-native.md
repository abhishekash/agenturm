# Native macOS Apple Silicon B07 PTY and terminal-restoration qualification (BLOCKED)

22 December 2026 · branch `v2/b07native-followup` · follow-up base `7b8931cab5915949841d656962b8d2c618980d3d` · original base `2a9af1cabb5fd524985c44841bca1ebf5b55a439` · workflow/script commit `36683f07f4ed55d2adb6af9fc2e6fdfdbfb3bf21` · fixture fixes `1189a44973240444d5c8a4bc3e1c9737e59a8e9e` ([PR #654](https://github.com/abhishekash/agenturm/pull/654), merged as `eb0980094cba95516718dde6782b7576a280510f`) · cleanup fix `03ba9b1ad63f82de0286269e4780bec1c3bdebca` ([PR #661](https://github.com/abhishekash/agenturm/pull/661), open) · **Native macOS qualification: BLOCKED** · synthetic isolated temporary homes only

[Self-contained HTML](v2-b07-native.html) · Workflow: `.github/workflows/native-macos-b07.yml` (`Native macOS B07 qualification`) · Script: `scripts/qualify-native-macos.sh` · B07 tests: `crates/applications/agenturm-app/tests/storage_v2_immediate.rs`, `crates/applications/agenturm-app/tests/macos_terminal_workflows.rs`

> **Native qualification status: BLOCKED — a native run executed and failed, and no post-fix native pass exists.**
> The first executed Apple Silicon run (`51145180111`) captured real Darwin/arm64 evidence: `storage_v2_immediate v2_b07_` observed **3 passed / 1 failed / 0 ignored**, and `macos_terminal_workflows` observed **7 passed / 2 failed / 1 ignored**. Root causes were fixed in PR #654 (macOS terminal fixtures) and PR #661 (cleanup snapshot symlink rejection in production code). Subsequent native attempts (`51153334786` and `51159058015`) never acquired a hosted `macos-15` runner and were cancelled with zero steps. No native run after the fixes has produced the required 4/0/0 and 9/0/1 pass counts. Linux results, including passing local tests after the fixes, are not native macOS qualification and are not reported as a pass.

## Gap reproduced at base

- `git grep -nE 'macos_terminal_workflows|storage_v2_immediate|v2_b07_' 2a9af1cabb5fd524985c44841bca1ebf5b55a439 -- .github/workflows` returned no matches. At the frozen base, no CI workflow built or ran these B07 tests natively on Apple Silicon.
- `docs/reviews/v2-immediate.md` records its B07 results as Linux x86_64 only and explicitly defers native macOS execution. Linux cannot substitute for native macOS qualification.
- The repository has no registered self-hosted Actions runners: `gh api repos/abhishekash/agenturm/actions/runners` returned `{"runners":[],"total_count":0}` on 22 December 2026 at 21:30Z.

## Qualification assets

| Path | Purpose |
|---|---|
| `.github/workflows/native-macos-b07.yml` | Workflow `Native macOS B07 qualification`; job `native-macos-b07`, name `Qualify B07 storage and PTY terminal workflows on Apple Silicon`, `runs-on: macos-15`, 45-minute timeout. Triggers on `pull_request`, path-filtered `push` to `main`, and `workflow_dispatch`; cancels superseded PR runs; uses read-only contents permission and pinned checkout/upload actions. Installs Rust 1.100.0 (minimal) and `tmux` via Homebrew if missing, asserts Darwin/arm64, runs the script, records a job summary, and uploads `$RUNNER_TEMP/agenturm-b07-native/` as artifact `agenturm-b07-native-macos` with `if: always()` and `if-no-files-found: error`. |
| `scripts/qualify-native-macos.sh` | Reproducible driver. Rejects anything except Darwin/arm64; requires a clean worktree and a new/empty output directory outside the repository; asserts `rustc`/`cargo` 1.100.0; uses isolated temporary homes; builds `agenturm`, `agenturm-plugin-host`, and `agenturm-pi-harness`; verifies arm64 slices with `lipo`; exports absolute runtime binary paths; runs the exact B07 and macOS PTY/terminal tests with `--nocapture`; parses pass/fail/ignored counts; fails on skip sentinels; records OS, architecture, compiler, tool versions, commit SHAs, environment, binary hashes, and clean worktree state. |
| `docs/reviews/v2-b07-native.md`, `docs/reviews/v2-b07-native.html` | This evidence and blocker record in Markdown and self-contained HTML. |

## Native execution and observed failure (run 51145180111)

This run did acquire a GitHub-hosted Apple Silicon runner and executed the qualification commands. It failed on the actual B07 tests.

| Field | Observed value |
|---|---|
| Workflow run | `51145180111`, event `pull_request`, head SHA `cf7b98958b7cf43ea7faf34582ce51825f80eaac`, URL `https://github.com/abhishekash/agenturm/actions/runs/51145180111` |
| Job | `157950919540`, runner `GitHub Actions 1000018838`, labels `macos-15`, executed `2026-12-22T19:09:44Z`–`19:12:18Z` |
| Tested checkout | commit `d7ece57fb047f4c3fcf79131774c642ef2a52e29`, tree `de0e2dfa473da12b8f62bdbf9f97ceebd6324d4c` (PR merge ref) |
| OS / architecture | macOS `15.8.3` build `24H241`; `uname -s` `Darwin`; `uname -m` `arm64`; kernel `24.6.0`; CPU `Apple M1 (Virtual)` |
| Compiler / toolchain | `rustc 1.100.0 (0ef1bc386 2026-11-09)` `aarch64-apple-darwin`; `cargo 1.100.0 (3acc79c0c 2026-11-05)`; Apple clang `17.0.0`; Xcode `16.4` build `16F6`; `tmux 3.8a` at `/opt/homebrew/bin/tmux` |
| Runtime environment | `AGENTURM_RUNTIME_PLUGIN_HOST` and `AGENTURM_RUNTIME_PI_ADAPTER` set to absolute built binaries; synthetic isolated `TMPDIR` `/var/folders/q5/xlpmsm3s0x30clpb_kxky0lr0000gn/T//agenturm-b07-native.3bslJssT/tmp`; worktree clean after `yes` |
| `storage_v2_immediate` (`v2_b07_`) | **FAILED: 3 passed, 1 failed, 0 ignored**, exit 101. `v2_b07_policy`, `v2_b07_compact`, `v2_b07_compatibility` passed; `v2_b07_preview` failed at `storage_v2_immediate.rs:336` with `left: 0`, `right: 6` (`operations.eligible_records`). Compact metrics matched the Linux expectations: `removed_observations=1200 maintenance_batches=3 before_main_bytes=884736 after_main_bytes=417792 reclaimed_bytes=466944 before_total_bytes=1003520 after_total_bytes=536576 free_pages_before=112 free_pages_after=0 retained_observations=11`. |
| `macos_terminal_workflows` | **FAILED: 7 passed, 2 failed, 1 ignored**, exit 101, no skip sentinels. Failures: `tmux_new_window_opens_exactly_one_named_cockpit_window` (`macos_terminal_workflows.rs:986`, `tmux start failed: error connecting to /private/var/folders/.../agenturm-d028-terminal-.../tmux.sock (File name too long)`) and `pty_named_session_prompt_focus_copy_attention_resize_and_cleanup` (timed out after 30s waiting for `COPY_MARKER_028`; 60×18 screen intentionally clipped the title to `COPY_MARKER…`). The ignored test was the pre-existing manual GUI fixture `write_manual_native_gui_fixture`. |
| Binary SHA-256 (all `arch=arm64`) | `agenturm` `fa362d9c544449d428c55cf251c1a9f3476b954b5d326539edf48839d091631e`; `agenturm-plugin-host` `c75743b993634bac5de0162ab58dca8f5b42545bf91a7b4cbad51527bcb952be`; `agenturm-pi-harness` `4e4c43237c20525f6afac2af2b4fdb75bebea4b3fedc434bf7223c8cd9d045dc` |
| Artifact | Uploaded as `agenturm-b07-native-macos` with `qualification.txt`, `environment.txt`, `os.txt`, `rustc-version.txt`, `cargo-version.txt`, `compiler-version.txt`, `xcode-version.txt`, `tmux.txt`, `build.log`, `storage_v2_immediate.log`, `macos_terminal_workflows.log`, and `binary-sha256.txt`. |

Earlier PR #654 run `51141330161` (head `36683f07f4ed55d2adb6af9fc2e6fdfdbfb3bf21`, job `157937542942`) never acquired a runner, remained queued from `18:51:57Z` to `19:06:58Z`, and was cancelled with zero steps; it produced no test evidence.

## Root causes and fixes

| Failure | Root cause | Fix | Verification state |
|---|---|---|---|
| `tmux_new_window_opens_exactly_one_named_cockpit_window` Unix socket path too long | The fixture root under macOS `/private/var/folders/.../T/...` made `tmux.sock` exceed the macOS `sockaddr_un` limit. | PR #654 changed the tmux test fixture to create a private mode-0700 short socket directory under `/tmp` (`ShortTmuxSocket`) and pass that socket to every tmux invocation. | Local Linux filtered terminal test passed (1/0/0); not yet verified by a native pass. |
| `pty_named_session_prompt_focus_copy_attention_resize_and_cleanup` timeout waiting for `COPY_MARKER_028` | On the minimum 60×18 terminal the command center intentionally clips the long title to `COPY_MARKER…`; the test waited for the unclipped marker on that narrow frame. | In PR #654 the narrow-size assertion expects the clipped `COPY_MARKER…` plus `Approval`/`Needs you`; later wide-size assertions still require the full marker and attention controls. | Local Linux filtered terminal test passed (1/0/0); not yet verified by a native pass. |
| `v2_b07_preview` eligible records 0 instead of 6 | `PrivateSnapshotDir::create` used `std::env::temp_dir()` without canonicalization. macOS `TMPDIR` is under `/var/folders/...` (a symlink to `/private/var`). `read_workspace_snapshot` opens SQLite with `SQLITE_OPEN_NOFOLLOW`, and SQLite's path resolution returns `SQLITE_OK_SYMLINK`/`SQLITE_CANTOPEN_SYMLINK` when **any** path component is a symlink. Saved-task protection therefore degraded to Unknown and all 12 scanned candidates were excluded (`eligible_records = 0`). | PR #661 canonicalizes the temp base with `fs::canonicalize` before creating private mode-0700 snapshot directories in `crates/storage/agenturm-store/src/cleanup_preview.rs`. PR #654 also retained a diagnostic assertion message that prints the cleanup preview report on failure. | Local Linux `v2_b07_preview` passed 1/0/0; **not yet verified natively** because the PR #661 native job was not acquired. |

PR #654 (`1189a449`) was admin-merged at `2026-12-22T20:00:08Z` before its rerun `51153334786` completed. PR #661 (`03ba9b1a`, base `7b8931ca`) contains the production cleanup fix and remains open; it must not be treated as native-qualified until a native pass is captured.

## Native reruns and exact blocker

| Run | PR/head | Job and timing | Outcome | Observed native counts / artifact |
|---|---|---|---|---|
| `51145180111` | #654 `cf7b9895` | `157950919540`; acquired `GitHub Actions 1000018838`; 19:09:44Z–19:12:18Z | `failure` — tests executed | 3/1/0 storage; 7/2/1 terminal; artifact downloaded |
| `51153334786` | #654 `1189a449` | `157979343566`; queued 19:47:53Z–20:02:54Z | `failure` — job `cancelled`, runner never acquired | 0 steps, 0 counts, no artifact |
| `51159058015` | #661 `03ba9b1a` | `157999195074`; queued 20:14:46Z–20:29:46Z | `failure` — job `cancelled`, runner never acquired | 0 steps, 0 counts, no artifact |

For both cancelled reruns, the check-run annotations were:

- Failure annotation: `The job was not acquired by Runner of type hosted even after multiple attempts`
- Notice annotation: `Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.`

Run `157999195074` job API URL: `https://api.github.com/repos/abhishekash/agenturm/actions/jobs/157999195074`; run URL: `https://github.com/abhishekash/agenturm/actions/runs/51159058015`. A `workflow_dispatch` run `51156712056` on `main` remained pending behind queued jobs and was cancelled as superseded after the root cause was identified; it had no job or execution.

The post-fix blocker is external GitHub-hosted macOS arm64 capacity. There is still no self-hosted runner. The fix for the observed `v2_b07_preview` failure has not executed on a native runner.

## Expected counts and fail-closed gates

These are assertions encoded in `scripts/qualify-native-macos.sh`, not a native pass:

| Target | Required native pass counts | Notes |
|---|---|---|
| `storage_v2_immediate` with filter `v2_b07_` | 4 passed, 0 failed, 0 ignored | `v2_b07_policy`, `v2_b07_preview`, `v2_b07_compact`, `v2_b07_compatibility`. |
| `macos_terminal_workflows` | 9 passed, 0 failed, 1 ignored | 9 active tests; ignored pre-existing manual GUI fixture `write_manual_native_gui_fixture`. |

The script fails closed if those exact counts are not met or if either skip sentinel appears: `skipping prompt-list PTY workflow: set AGENTURM_RUNTIME_PLUGIN_HOST and AGENTURM_RUNTIME_PI_ADAPTER to absolute built binaries` or `skipping tmux window workflow: tmux is not installed`.

## Validation actually run

| Command / check | Result |
|---|---|
| `bash -n scripts/qualify-native-macos.sh` | Passed (exit 0). |
| Workflow YAML parse with PyYAML | Parsed; name `Native macOS B07 qualification`, `runs-on: macos-15`. |
| `bash scripts/qualify-native-macos.sh <absent-dir>` on Linux | Exited 2 at the Darwin/arm64 guard without creating the directory (host guard only, not a test run). |
| `cargo fmt --check` | Passed. |
| `git diff --check` | Passed. |
| Local Linux `cargo test --locked -p agenturm-app --test storage_v2_immediate v2_b07_preview -- --nocapture` after PR #661 | Passed 1/0/0 (Linux only, not native). |
| Local Linux filtered terminal tests for the two PR #654 fixture fixes | Passed 1/0/0 each (Linux only, not native). |
| `command -v shellcheck` | Unavailable; not run. |
| Native run `51145180111` | Executed on macOS 15.8.3 arm64; failed with observed counts 3/1/0 and 7/2/1; artifact downloaded. |
| Native reruns `51153334786`, `51159058015` | Cancelled by GitHub without acquiring a runner; zero steps/counts/artifacts. |

No Linux run is presented as native qualification. No native pass counts are claimed after the fixes because no post-fix run executed.

## Limitations and unresolved risks

- **Native qualification remains BLOCKED.** No post-fix native run executed. The production cleanup fix in PR #661 is verified only by Linux tests and code inspection; the native `v2_b07_preview` path must still be exercised on Darwin/arm64. PR #661 must not be merged or described as native-qualified without that evidence.
- **Hosted macOS arm64 capacity is external.** Both post-fix runs were cancelled after 15 minutes without runner acquisition, with explicit macOS arm64 capacity notices. No self-hosted runner exists. Retrying later or provisioning a trusted self-hosted Apple Silicon runner is required; provisioning infrastructure is outside this ticket.
- **Script pass path is not natively verified.** The native failed run exercised build, arm64 slice checks, binary hashing, isolated temp homes, test execution, artifact upload, and failure parsing. The success path (all gates passing and qualification status `PASS`) has not been observed natively.
- **Root cause coverage.** The `PrivateSnapshotDir` canonicalization addresses the observed snapshot open failure caused by `/var -> /private/var`. If another temp path is itself symlinked, canonicalization resolves it; other code paths that use `SQLITE_OPEN_NOFOLLOW` on user-supplied non-canonical paths were not changed and remain out of scope.
- **Runner image drift.** `macos-15` is a rolling hosted image and `tmux` is installed through Homebrew only when absent. Each artifact records OS, Xcode, compiler, and tmux versions; acceptance should compare those captured versions.
- **Intentional coverage limits.** The pre-existing ignored manual GUI fixture is not run. Tests use synthetic isolated temporary homes, not live Agenturm or provider histories. Compaction is not secure erasure.
- **Fail-closed inventory coupling.** Exact test counts and skip sentinels are asserted; future test changes intentionally require updating the expected counts and gate checks.
- **Merged history caveat.** PR #654 was merged before its post-fixture-fix rerun finished, so `origin/main` contains fixture fixes whose native qualification is still unconfirmed. PR #661 adds the production cleanup fix and remains open.

## Next action to unblock

When a hosted `macos-15` Apple Silicon runner is available (or an approved self-hosted Darwin/arm64 runner is configured), rerun workflow `Native macOS B07 qualification` for PR #661 (`03ba9b1a`, or the follow-up PR event/`workflow_dispatch`), download artifact `agenturm-b07-native-macos`, and verify: Darwin/arm64, macOS/Xcode/compiler/tmux versions, source and tested checkout/tree SHAs, arm64 binary SHA-256 hashes, `storage_v2_immediate` 4/0/0, `macos_terminal_workflows` 9/0/1, no skip sentinels, and clean worktree after. Only then replace this BLOCKED record with observed native pass evidence and complete qualification.

<footer>B07 follow-up native macOS qualification · Branch v2/b07native-followup · Follow-up base 7b8931cab5915949841d656962b8d2c618980d3d · Original base 2a9af1cabb5fd524985c44841bca1ebf5b55a439 · Fixture fixes 1189a449 (PR #654) · Cleanup fix 03ba9b1a (PR #661) · Native qualification BLOCKED (no post-fix host runner acquired) · Synthetic temporary homes only.</footer>
