# Agenturm Rust 0.3.23

## Keep Codex names after rollout cleanup

Codex keeps thread names, worker nicknames and workspaces in its read-only state database after it moves or deletes the original rollout file. Agenturm now keeps showing those labels when the native session ID and the database's recorded rollout path still identify the retained source.

A normal Codex cleanup no longer turns named sessions and workers into **Codex session** or **Codex worker** rows. The roster still rejects a mismatched source path, unsafe text or changed history, and live transcript replacement checks are unchanged.

This is display metadata only. Agenturm does not read prompts to fill a missing name, does not add a database schema migration and does not require reimporting existing history.

## Upgrade

Quit older cockpits and stop older collectors. Back up history with the previous executable before opening it with 0.3.23:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

Versions 0.3.20 through 0.3.23 use history schema 33. Upgrading from 0.3.19 migrates schema 32 to 33, and upgrading from stock 0.3.17 migrates schema 30 to 33. Older binaries cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing an old writer at the upgraded store.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer. Confirm `agenturm --version` reports **0.3.23**, then start a new cockpit.
