# Native terminal workflow matrix (D-028)

**Status:** Linux PTY/headless/tmux coverage passed in this session. Native macOS GUI cases for Terminal.app and iTerm2 are **not run** here (this worktree is on Linux with no macOS host and no paid credentials); the native commands and expected observations are below. A Linux pass is not evidence of macOS runtime behaviour.

All fixtures in this matrix are synthetic temporary archives under a disposable `HOME`, a generated database and a local PTY or isolated tmux socket. No user history, prompt, clipboard, credential or notification center is read. Evidence contains only test names, counts, OS/terminal/tool versions and synthetic marker names.

## Completed automated matrix

| Environment | OS / version | Terminal or backend / version | Mode | Cases exercised | Result |
| --- | --- | --- | --- | --- | --- |
| Linux headless host | Ubuntu 24.04.5 LTS, kernel `7.0.0-44-generic`, x86_64 | no GUI; isolated PTY + isolated tmux | PTY, tmux, headless CLI | Named session roster owner, prompt list open/dismiss, Unicode/multiline reader, resize navigation, single copy delivery, live attention event, normal/rapid-size exit cleanup, tmux `--new-window`, headless `--new-window`, attention delivery/denied/missing notifier, interrupt during launch | **PASS** (`macos_terminal_workflows`, see validation log below) |
| Linux PTY | Ubuntu 24.04.5 LTS, kernel `7.0.0-44-generic`, x86_64 | tmux 3.4 | PTY inside tmux | `tmux_new_window_opens_exactly_one_named_cockpit_window` | **PASS** |
| Linux existing regression suites | Ubuntu 24.04.5 LTS, x86_64 | Rust 1.100.0 | headless unit/integration | `agenturm-ui --lib`, `agenturm-app --test new_window`, `agenturm-app --test attention` | **PASS** |
| macOS native PTY/headless | **not run in this worktree** (native Apple Silicon runner required) | macOS 15 arm64 expected; PTY/headless | deterministic tests | Same `macos_terminal_workflows` cases; macOS launcher handoff and notification-denied assertions are compiled/run there | **SKIPPED — pending native qualification** |
| macOS Terminal.app | **not run** | real GUI Terminal.app | real GUI | Native manual checklist below | **NOT TESTED — hardware/GUI pending** |
| macOS second terminal (iTerm2) | **not run / not installed here** | real GUI iTerm2 if present | real GUI | Native manual checklist below; injected `osascript` selection/fallback is covered by the `new_window` suite | **NOT TESTED — hardware/GUI pending** |
| Existing SwiftTerm/AppKit visual host | previously qualified in [macOS visual evidence](cockpit-macos-visual.md) on macOS 15.8.2 arm64, SwiftTerm 1.20.0 | SwiftTerm AppKit view | real GUI emulator | Release frame comparison only, not Terminal.app/iTerm2 | Reference only; not a D-028 Terminal.app pass |

### What the automated Linux run proved

- A synthetic named session (`Named session 支払い COPY_MARKER_028`) is selected by exact owner, its task title and Unicode width survive narrow (`60×18`), unsupported (`42×10` “Terminal too small”), and large (`140×40`) windows, and navigation still works after resize.
- Opening/dismissing the prompt list returns focus to the command center; the reader displays a synthetic multiline prompt with CJK, combining accent and ZWJ emoji; `[`/`]` navigation after resize shows the exact adjacent prompt and never displays assistant/tool sentinels.
- One explicit copy produces one OSC 52 payload containing `COPY_MARKER_028` and `Loaded metadata view`; a second wait does not duplicate it. The native macOS pasteboard backend was not exercised by the Linux run; the remote-terminal fallback is exercised deterministically via `SSH_CONNECTION`, and the injected sink tests in `agenturm-ui --lib` cover native absence, denial, timeout, closed pipe and no double-delivery.
- A fresh attention request committed while the cockpit is open appears with its exact owner and `Approval requested`; `attention watch --once --desktop` delivers one minimal notification for one fresh request, keeps denied/missing-notifier requests pending/seen-unasked, reports `unavailable`/`failed` honestly, and includes no private session/task sentinel in argv.
- `cockpit --new-window` in an isolated tmux 3.4 server opens exactly one window named `Agenturm`, shows the named session from the exact archive, does not open duplicates, and exits cleanly on `q`. Headless `--new-window` with no launcher/GUI reports the recoverable “current terminal / --once” guidance without leaking private content.
- Normal exit and rapid resize leave the PTY line discipline equal to its baseline, leave alternate screen, restore the cursor, disable mouse capture, and leave no child process group. Ctrl-C as a key during launch exits and restores/reaps cleanly.

### Blocking defect found outside this ticket's file ownership

- **External `SIGINT`/`SIGTERM` during an active cockpit do not restore the terminal.** Filed as **`agenturm-364`** (blocks `agenturm-el1`). On Linux through a real PTY, sending `SIGINT` or `SIGTERM` to the cockpit process group exits by signal while leaving the PTY in raw mode (no `ICANON`/`ECHO`/`ISIG`) with the alternate screen entered (`ESC[?1049h`) and not left (no `ESC[?1049l`). Ctrl-C **key** during launch and normal `q`/rapid-resize exit do restore cleanly. The ignored regression test `external_signal_during_cockpit_restores_terminal_and_reaps_child` in `crates/applications/agenturm-app/tests/macos_terminal_workflows.rs` reproduces the failure and asserts the expected restore/reap behavior; it fails when run with `--ignored --exact` until the core cockpit terminal loop installs bounded signal handling. D-025/D-026/D-027 backends are not involved and were not changed.

### Degraded paths and ownership boundaries

- Clipboard unavailable/denied/timeout/closed-pipe: covered by `agenturm-ui` injected backend tests and fake sinks (D-025 ownership). Real macOS `pbcopy` denial/absence cannot be forced deterministically on a GUI Mac without modifying the backend; the native runbook includes a disposable-session clipboard check and the remote-terminal fallback is covered above.
- Notification denied (macOS `-1743`/`-10810`) and missing notifier: covered by D-026 tests and `attention_desktop_delivers_once_and_reports_degraded_permission_without_leaks` with a fake `osascript` in `PATH`; real Notification Center allow/deny is in the native checklist.
- New-window automation denial, missing GUI and missing terminal: covered by existing `new_window` tests with injected `osascript`; real Terminal.app/iTerm2 automation is in the native checklist.
- No D-025/D-026/D-027 backend changes were needed by this validation work.

## Native macOS reproducible checks

Run on an Apple Silicon Mac from the repository root (no Apple Developer account, certificate, notarization or paid credential required):

```sh
# Record actual host and terminal versions for the matrix.
sw_vers -productVersion
uname -m
rustc -Vv
/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' \
  /System/Applications/Utilities/Terminal.app/Contents/Info.plist 2>/dev/null || true
/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' \
  /Applications/iTerm.app/Contents/Info.plist 2>/dev/null || true
[[ -x /Applications/iTerm.app/Contents/MacOS/iTerm2 ]] && /Applications/iTerm.app/Contents/MacOS/iTerm2 --version || true
tmux -V || true
launchctl managername || true

# Build the real runner, plugin host and Pi fixture adapter, then run the native
# deterministic PTY/headless/macOS suites.
cargo build --locked --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness
export AGENTURM_RUNTIME_PLUGIN_HOST="$PWD/target/debug/agenturm-plugin-host"
export AGENTURM_RUNTIME_PI_ADAPTER="$PWD/target/debug/agenturm-pi-harness"
cargo fmt --all -- --check
cargo test --locked -p agenturm-ui --lib
cargo test --locked -p agenturm-app --test new_window
cargo test --locked -p agenturm-app --test attention
cargo test --locked -p agenturm-app --test macos_terminal_workflows -- --nocapture

# Optional disposable named-session archive for the real GUI checklist below
# (sets up a silent attention baseline and one fresh synthetic request).
work=$(mktemp -d)
AGENTURM_D028_GUI_DIR="$work/gui" cargo test --locked -p agenturm-app \
  --test macos_terminal_workflows write_manual_native_gui_fixture -- --ignored --nocapture

# Optional real GUI SwiftTerm/AppKit frame check that already exists in the repo:
swift build --package-path scripts/usability/macos_emulator --scratch-path "$work/view" -c release
# Follow docs/usability/cockpit-macos-visual.md for the pinned baseline/candidate invocation.
```

Record the printed host/terminal versions and executed counts without attaching private shell output. Only report native macOS as passed after those commands (including the GUI checklist) actually run on Darwin.

### Real Terminal.app and second-terminal (iTerm2) manual checklist

Use a disposable shell and a synthetic archive only. A fresh terminal window/tab is the GUI under test; capture only synthetic titles/markers, never a real prompt or clipboard.

```sh
# Build a synthetic archive with the existing fixture helper (all five adapters
# are required by fixture.py; build them once with cargo build --locked --bins).
work=$(mktemp -d)
PYTHONPATH=scripts/usability python3 - "$work" "$PWD/target/debug" <<'PY'
import sys
from pathlib import Path
from fixture import seed
f = seed(Path(sys.argv[1]) / "home", Path(sys.argv[2]))
print(f"HOME={f.home}")
print(f"DB={f.db}")
PY
```

In Terminal.app **and**, where installed, iTerm2 (open a new window in each; record `TERM_PROGRAM`, `TERM` and `tty`):

1. Before launching, run `stty -g > "$work/before-stty"` in that terminal shell.
2. Run with the isolated environment printed above:
   `env -i HOME=<HOME> PATH=/usr/bin:/bin LANG=C.UTF-8 TERM=xterm-256color TMPDIR=<work> "$PWD/target/debug/agenturm" cockpit --db <DB>`.
   Expected: `Checkout review · 支払い` and `Clipboard image` appear; no private payload canary appears.
3. Focus the prompt list with `P`, **Enter** to open the reader, verify the synthetic prompt `Inspect the checkout screenshot`, navigate `[`/`]`, dismiss with `Esc`, `Esc`. Focus returns to the command center with the same selected owner.
4. Resize the window narrow (`60×18`), large (`120×36`) and back; navigate with `/`, arrows and `Esc`; verify no stale text, no garbled CJK/emoji clipping at the seam, and selection survives.
5. Select the synthetic task and press `c`; in a **disposable** GUI session run `pbpaste | grep -F 'Checkout review'` and `pbpaste | grep -F 'fixture-payload-not-for-display'` (expected: first matches, second finds nothing). Do not print unrelated clipboard contents.
6. For attention allow/deny: use the deterministic `attention` test/fake notifier for repeatable evidence; for a live GUI probe use a fresh synthetic request and run `attention watch --once --desktop --db <DB>` with notifications allowed, then deny Agenturm/osascript notification permission and repeat with a fresh synthetic request. Expected: at most one minimal `Approval requested.` notification per request; denied/unavailable leaves the request pending and reports unavailable; no prompt/task/session identifiers appear in the banner.
7. Check new-window handoff: run `agenturm cockpit --new-window --db <DB>` from the disposable shell. Expected: exactly one new terminal window opens in the same workspace with the exact synthetic session; deny Automation permission for Terminal/iTerm2 and repeat to confirm recoverable guidance naming `tmux`, current terminal and `--once`. Test iTerm2 when installed by launching from iTerm2 (`TERM_PROGRAM=iTerm.app`) and verify Terminal fallback when iTerm automation fails.
8. Press `q`; run `stty -g > "$work/after-stty"` and `diff "$work/before-stty" "$work/after-stty"` (expected: no difference). Confirm no prompt/cursor/alternate-screen residue and no child `agenturm` process remains (`pgrep -P $$ agenturm` or `ps -o pid,ppid,command -p $$`).
9. Interrupt during launch: start the cockpit and send Ctrl-C before the first frame; verify the shell returns, `stty` matches, cursor is visible and no child remains. Also send an external `SIGINT`/`SIGTERM` to the process group during an active cockpit: this currently reproduces blocker `agenturm-364` (raw mode and alternate screen left active) and must be reported as a failed case until that defect is fixed.
10. Repeat the same checks over `tmux -L <disposable-socket> new-session` (or run the automated tmux test above on the native host).

Cleanup the disposable directory and any disposable terminal only after copying the version/result rows into this matrix. Do not copy real user history, clipboard contents, screenshots with private text or credentials into evidence.

## Validation log from this Linux worktree

Platform: Ubuntu 24.04.5 LTS, Linux `7.0.0-44-generic` x86_64, Rust 1.100.0, Python 3.12.3, tmux 3.4, no GUI terminal session. All commands ran with `CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0` and `--locked` where applicable:

- `cargo fmt --all -- --check` — passed.
- `cargo test --locked -p agenturm-ui --lib` — **287 passed, 0 failed, 1 ignored**.
- `cargo test --locked -p agenturm-app --test new_window` — **8 passed, 0 failed**.
- `cargo test --locked -p agenturm-app --test attention` — **7 passed, 0 failed, 4 ignored** (existing opt-in PTY/benchmark ignores).
- `AGENTURM_RUNTIME_PLUGIN_HOST=... AGENTURM_RUNTIME_PI_ADAPTER=... cargo test --locked -p agenturm-app --test macos_terminal_workflows -- --test-threads=1` — **6 passed, 0 failed, 2 ignored** (`write_manual_native_gui_fixture` manual helper; `external_signal_during_cockpit_restores_terminal_and_reaps_child` reproduces blocker `agenturm-364` and passes only after terminal-signal restore is fixed).
- `cargo check --workspace --all-targets --locked` — passed.
- `cargo clippy --locked -p agenturm-app --all-targets -- -D warnings` — passed.

No macOS runtime result is claimed from this host. The blocking external-signal defect (`agenturm-364`) and native macOS GUI qualification gaps remain explicit; see the PR description and Beads `agenturm-el1` comment for the exact commit SHA, PR link and any later native evidence.
