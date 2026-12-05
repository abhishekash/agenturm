# Agenturm Rust 0.3.22

## See why a Codex run failed

Codex records a structured error when a turn ends in `task_complete`. Agenturm now classifies that error into a closed failure cause: network permission revoked, provider authentication, provider rate limit, context limit, sandbox permission, or network failure.

The selected task shows the cause, for example **Run failed · Network permission revoked**, instead of **Failure cause not recorded**. Classification happens from the provider message but only the closed code is retained; raw error text can contain prompts, paths or credentials and is never stored.

## Upgrade

Quit older cockpits and stop older collectors. Back up history with the previous executable before opening it with 0.3.22:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

Versions 0.3.20 through 0.3.22 use history schema 33. Upgrading from 0.3.19 migrates schema 32 to 33, and upgrading from stock 0.3.17 migrates schema 30 to 33. Older binaries cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing an old writer at the upgraded store.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer. Confirm `agenturm --version` reports **0.3.22**, then start a new cockpit.
