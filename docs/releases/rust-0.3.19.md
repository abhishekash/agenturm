# Agenturm Rust 0.3.19

## See which session needs you

The Agents view shows pending requests first in the status field. When permission coverage is partial, the selected task shows its last reported lifecycle state. A dash means the archive has no recognized lifecycle state for that session. Today uses your local calendar date, and the filter counts follow your selection. The cockpit header now shows the running version.

Press **M** on a session to see its recorded approval requests, decisions and closures. Ordinary tool executions stay in activity. The task preview shows the latest decision in recent evidence when available. For OpenCode provider failures, the preview can show the HTTP status, a recognized quota limit and the provider’s reported retry delay.

## Choose which harnesses send traces

Run **agenturm** in a terminal to see the local tracing prompt on first interactive launch. Press **E** to open setup, **Space** to toggle a harness and **Enter** to apply. Press **S** to skip. Reopen setup from **Ctrl+P → Manage local tracing**. Start a new harness session after applying and open **Traces** to see received spans.

Setup supports qualified versions of Claude Code, Codex, OpenCode and Pi. Kiro appears read-only when detected. Opening a database explicitly with **--db** opens its history directly. [Harness versions and settings](https://github.com/abhishekash/agenturm/blob/rust-v0.3.19/docs/usage.md#choose-which-agents-send-local-traces)

## Upgrade

Quit the old cockpit, update, and run `agenturm --version` to confirm **0.3.19**. The history schema remains at 32 for upgrades from 0.3.18. Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer.
