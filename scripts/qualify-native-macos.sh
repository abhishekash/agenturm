#!/usr/bin/env bash
# Native Apple Silicon qualification for the B07 storage and terminal/PTY
# workflows. Linux execution is rejected: Linux results are not macOS evidence.
set -euo pipefail

usage() {
    echo "Usage on an Apple Silicon Mac: $0 <empty-or-new-output-directory>" >&2
    exit 2
}

if [[ $# -ne 1 || -z $1 || $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    usage
fi

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
output_dir=$1
case "$output_dir" in
    /*) ;;
    *) output_dir="$PWD/$output_dir" ;;
esac
if [[ -e $output_dir ]]; then
    if [[ ! -d $output_dir || -n $(ls -A "$output_dir") ]]; then
        echo "Output directory must be empty or absent: $output_dir" >&2
        exit 2
    fi
else
    mkdir -p "$output_dir"
fi
output_dir=$(cd "$output_dir" && pwd -P)
case "$output_dir/" in
    "$repo_root"/*)
        echo "Output directory must be outside the repository: $output_dir" >&2
        exit 2
        ;;
esac

cd "$repo_root"

if [[ -n $(git status --porcelain) ]]; then
    echo "Worktree must be clean before native qualification." >&2
    git status --short >&2
    exit 2
fi

for tool in cargo rustc tmux shasum lipo tee awk grep; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "Required tool is missing: $tool" >&2
        exit 1
    fi
done

rustc_line=$(rustc --version)
case "$rustc_line" in
    "rustc 1.100.0 "*) ;;
    *)
        echo "Expected rustc 1.100.0, found: $rustc_line" >&2
        exit 1
        ;;
esac
cargo_line=$(cargo --version)
case "$cargo_line" in
    "cargo 1.100.0 "*) ;;
    *)
        echo "Expected cargo 1.100.0, found: $cargo_line" >&2
        exit 1
        ;;
esac

work_dir=$(mktemp -d "${TMPDIR:-/tmp}/agenturm-b07-native.XXXXXXXX")
trap 'rm -rf "$work_dir"' EXIT
run_tmp="$work_dir/tmp"
mkdir -p "$run_tmp"

# Test helpers create their synthetic homes, histories, fixtures, and PTY
# transcripts under TMPDIR and remove them on drop. Override TMPDIR so those
# temporary files stay inside the isolated qualification workspace.
export TMPDIR="$run_tmp"
export CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"

if [[ -n ${AGENTURM_B07_NATIVE_TARGET_DIR:-} ]]; then
    target_dir=$AGENTURM_B07_NATIVE_TARGET_DIR
    case "$target_dir" in
        /*) ;;
        *)
            echo "AGENTURM_B07_NATIVE_TARGET_DIR must be an absolute path" >&2
            exit 2
            ;;
    esac
    mkdir -p "$target_dir"
    target_dir=$(cd "$target_dir" && pwd -P)
else
    target_dir="$work_dir/target"
    mkdir -p "$target_dir"
fi

export AGENTURM_RUNTIME_PLUGIN_HOST="$target_dir/debug/agenturm-plugin-host"
export AGENTURM_RUNTIME_PI_ADAPTER="$target_dir/debug/agenturm-pi-harness"

tested_commit=$(git rev-parse HEAD)
tested_tree=$(git rev-parse HEAD^{tree})
branch=$(git symbolic-ref --short -q HEAD || echo detached)
started_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
source_commit=${AGENTURM_B07_SOURCE_COMMIT:-$tested_commit}
base_commit=${AGENTURM_B07_BASE_COMMIT:-}
runner_url=${AGENTURM_B07_RUNNER_URL:-}
if [[ -z $runner_url && -n ${GITHUB_RUN_ID:-} ]]; then
    runner_url="${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-}/actions/runs/${GITHUB_RUN_ID}"
fi
cpu_brand=$(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown)
macos_version=$(sw_vers -productVersion)
tmux_line=$(tmux -V)

{
    echo "Agenturm native macOS B07 qualification environment"
    echo "started_at_utc: $started_at"
    echo "source_commit: $source_commit"
    echo "base_commit: $base_commit"
    echo "tested_checkout_commit: $tested_commit"
    echo "tested_checkout_tree: $tested_tree"
    echo "checked_out_branch: $branch"
    echo "github_ref: ${GITHUB_REF:-}"
    echo "github_sha: ${GITHUB_SHA:-}"
    echo "github_run_id: ${GITHUB_RUN_ID:-}"
    echo "github_run_attempt: ${GITHUB_RUN_ATTEMPT:-}"
    echo "runner_url: $runner_url"
    echo "runner_name: ${RUNNER_NAME:-}"
    echo "runner_os: ${RUNNER_OS:-}"
    echo "runner_arch: ${RUNNER_ARCH:-}"
    echo "uname: $(uname -a)"
    echo "macos_version: $macos_version"
    echo "cpu_brand: $cpu_brand"
    echo "rustc: $rustc_line"
    echo "cargo: $cargo_line"
    echo "tmux: $tmux_line"
    echo "target_dir: $target_dir"
    echo "isolated_tmpdir: $run_tmp"
    echo "worktree_clean_before: yes"
} > "$output_dir/environment.txt"

{
    sw_vers
    echo
    uname -a
    echo
    sysctl -n hw.optional.arm64 2>/dev/null || true
    sysctl -n machdep.cpu.brand_string 2>/dev/null || true
} > "$output_dir/os.txt"
rustc --version --verbose > "$output_dir/rustc-version.txt"
cargo --version --verbose > "$output_dir/cargo-version.txt"
cc --version > "$output_dir/compiler-version.txt" 2>&1 || true
xcodebuild -version > "$output_dir/xcode-version.txt" 2>&1 || true
{
    echo "$tmux_line"
    command -v tmux
} > "$output_dir/tmux.txt"

echo "==> Building native qualification binaries"
cargo build --locked --target-dir "$target_dir" \
    --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness \
    2>&1 | tee "$output_dir/build.log"

for binary in "$target_dir/debug/agenturm" \
    "$target_dir/debug/agenturm-plugin-host" \
    "$target_dir/debug/agenturm-pi-harness"; do
    if [[ ! -x $binary ]]; then
        echo "Missing built executable: $binary" >&2
        exit 1
    fi
    if [[ $(lipo -archs "$binary") != arm64 ]]; then
        echo "Built executable is not arm64: $binary" >&2
        exit 1
    fi
done

hash_file="$output_dir/binary-sha256.txt"
: > "$hash_file"
record_binary_hash() {
    local label=$1
    local path=$2
    local digest
    local arch
    digest=$(shasum -a 256 "$path" | awk '{print $1}')
    arch=$(lipo -archs "$path" 2>/dev/null || echo unknown)
    printf '%s  arch=%s  %s  %s\n' "$digest" "$arch" "$label" "$path" >> "$hash_file"
}
record_binary_hash "agenturm" "$target_dir/debug/agenturm"
record_binary_hash "agenturm-plugin-host" "$target_dir/debug/agenturm-plugin-host"
record_binary_hash "agenturm-pi-harness" "$target_dir/debug/agenturm-pi-harness"

b07_log="$output_dir/storage_v2_immediate.log"
echo "==> Running exact B07 storage tests (filter v2_b07_)"
set +e
(
    cargo test --locked --target-dir "$target_dir" -p agenturm-app \
        --test storage_v2_immediate v2_b07_ -- --nocapture
) 2>&1 | tee "$b07_log"
b07_rc=${PIPESTATUS[0]}
set -e

b07_result_line=$(grep -E '^test result: (ok|FAILED)\.' "$b07_log" | tail -n 1 || true)
if [[ -n $b07_result_line ]]; then
    b07_result=$(printf '%s\n' "$b07_result_line" | awk '{print $3}' | tr -d '.')
    b07_passed=$(printf '%s\n' "$b07_result_line" | awk '{print $4}')
    b07_failed=$(printf '%s\n' "$b07_result_line" | awk '{print $6}')
    b07_ignored=$(printf '%s\n' "$b07_result_line" | awk '{print $8}')
else
    b07_result=missing
    b07_passed=0
    b07_failed=0
    b07_ignored=0
fi
b07_metrics=$(grep -F 'v2_b07_compact metrics:' "$b07_log" | tail -n 1 || true)

wf_log="$output_dir/macos_terminal_workflows.log"
echo "==> Running exact native macOS PTY/keyboard/terminal-restoration tests"
set +e
(
    cargo test --locked --target-dir "$target_dir" -p agenturm-app \
        --test macos_terminal_workflows -- --nocapture
) 2>&1 | tee "$wf_log"
wf_rc=${PIPESTATUS[0]}
set -e

wf_result_line=$(grep -E '^test result: (ok|FAILED)\.' "$wf_log" | tail -n 1 || true)
if [[ -n $wf_result_line ]]; then
    wf_result=$(printf '%s\n' "$wf_result_line" | awk '{print $3}' | tr -d '.')
    wf_passed=$(printf '%s\n' "$wf_result_line" | awk '{print $4}')
    wf_failed=$(printf '%s\n' "$wf_result_line" | awk '{print $6}')
    wf_ignored=$(printf '%s\n' "$wf_result_line" | awk '{print $8}')
else
    wf_result=missing
    wf_passed=0
    wf_failed=0
    wf_ignored=0
fi
wf_skipped_markers=no
if grep -Fq 'skipping prompt-list PTY workflow' "$wf_log" || \
    grep -Fq 'skipping tmux window workflow' "$wf_log"; then
    wf_skipped_markers=yes
fi

for test_target in storage_v2_immediate macos_terminal_workflows; do
    for candidate in "$target_dir"/debug/deps/"$test_target"-*; do
        if [[ -f $candidate && -x $candidate ]]; then
            record_binary_hash "test:$test_target:$(basename "$candidate")" "$candidate"
        fi
    done
done

overall_status=0
if [[ $b07_rc -ne 0 || $b07_result != ok || $b07_passed != 5 || $b07_failed != 0 || $b07_ignored != 0 ]]; then
    overall_status=1
fi
if [[ $wf_rc -ne 0 || $wf_result != ok || $wf_passed != 10 || $wf_failed != 0 || $wf_ignored != 1 || $wf_skipped_markers != no ]]; then
    overall_status=1
fi
if [[ -n $(git status --porcelain) ]]; then
    echo "Qualification mutated the source worktree." >&2
    git status --short >&2
    overall_status=1
fi

finished_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
if [[ $overall_status -eq 0 ]]; then
    status_word=PASS
else
    status_word=FAILED
fi

{
    echo "Agenturm native macOS B07 qualification"
    echo "status: $status_word"
    echo "started_at_utc: $started_at"
    echo "finished_at_utc: $finished_at"
    echo "source_commit: $source_commit"
    echo "base_commit: $base_commit"
    echo "tested_checkout_commit: $tested_commit"
    echo "tested_checkout_tree: $tested_tree"
    echo "checked_out_branch: $branch"
    echo "runner_url: $runner_url"
    echo "runner_name: ${RUNNER_NAME:-}"
    echo "runner_os: ${RUNNER_OS:-}"
    echo "runner_arch: ${RUNNER_ARCH:-}"
    echo "uname_s: $(uname -s)"
    echo "uname_m: $(uname -m)"
    echo "uname_r: $(uname -r)"
    echo "macos_version: $macos_version"
    echo "cpu_brand: $cpu_brand"
    echo "rustc: $rustc_line"
    echo "cargo: $cargo_line"
    echo "tmux: $tmux_line"
    echo "worktree_clean_after: $(if [[ -z $(git status --porcelain) ]]; then echo yes; else echo no; fi)"
    echo "synthetic_tmpdir: $run_tmp"
    echo "storage_v2_immediate_command: cargo test --locked --target-dir $target_dir -p agenturm-app --test storage_v2_immediate v2_b07_ -- --nocapture"
    echo "storage_v2_immediate_result: result=$b07_result passed=$b07_passed failed=$b07_failed ignored=$b07_ignored exit=$b07_rc"
    [[ -z $b07_metrics ]] || echo "storage_v2_immediate_metrics: $b07_metrics"
    echo "macos_terminal_workflows_command: cargo test --locked --target-dir $target_dir -p agenturm-app --test macos_terminal_workflows -- --nocapture"
    echo "macos_terminal_workflows_result: result=$wf_result passed=$wf_passed failed=$wf_failed ignored=$wf_ignored exit=$wf_rc skipped_markers=$wf_skipped_markers"
    echo "runtime_env: AGENTURM_RUNTIME_PLUGIN_HOST=$AGENTURM_RUNTIME_PLUGIN_HOST AGENTURM_RUNTIME_PI_ADAPTER=$AGENTURM_RUNTIME_PI_ADAPTER"
    echo "expected_counts: storage_v2_immediate=5/0/0, macos_terminal_workflows=10/0/1"
    echo "binary_hashes_file: binary-sha256.txt"
    echo "logs: build.log storage_v2_immediate.log macos_terminal_workflows.log"
} > "$output_dir/qualification.txt"

if [[ $overall_status -ne 0 ]]; then
    echo "Native macOS B07 qualification FAILED; see $output_dir/qualification.txt" >&2
    exit 1
fi

cat "$output_dir/qualification.txt"
echo "Native macOS B07 qualification PASSED"
