# Agenturm Rust 0.3.21

## Keep archives in recorded order

An explicit archive now keeps its roster ordered by retained activity. Native file clocks still drive **Updated** during live follow collection, but they no longer reorder a database opened with **--db** when copied, restored or fixture transcripts have fresh mtimes.

The live roster behavior from 0.3.20 is unchanged: native session titles, one line per task, native-source **Updated**, muted **Running** for stale lifecycles, writer-lease retry, and the faster sparse trace and MCP pages.

## Upgrade

Quit older cockpits and stop older collectors. Back up history with the previous executable before opening it with 0.3.21:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

Versions 0.3.20 and 0.3.21 use history schema 33. Upgrading from 0.3.19 migrates schema 32 to 33, and upgrading from stock 0.3.17 migrates schema 30 to 33. Older binaries cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing an old writer at the upgraded store.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer. Confirm `agenturm --version` reports **0.3.21**, then start a new cockpit.
