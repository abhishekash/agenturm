# Agenturm Rust 0.3.24

## Stable roster status bands

Agents now uses one status order in every grouping mode: open requests, current Working, current Ready, other recorded attention or wait states, then everything else. A newer Ready or inactive row can no longer appear above an older Working row because a different project or source contains a newer row.

Within a status band, the newest group section comes first and rows inside that section remain newest-first. With grouping off, the whole band is newest-first. Grouped headings now name the status band and count only that section, so the same project can appear under both **Working** and **Ready**.

Folded delegates no longer promote their parent or project into a higher band. Expanding the tree lets the child take its own place in the ordering. Selection stays bound to the exact source and session, and stale or unconfirmed lifecycle states remain in the ordinary rows rather than entering current Working or Ready.

## Upgrade

Quit older cockpits and stop older collectors. Back up history with the previous executable before opening it with 0.3.24:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

Versions 0.3.20 through 0.3.24 use history schema 33. Upgrading from 0.3.19 migrates schema 32 to 33, and upgrading from stock 0.3.17 migrates schema 30 to 33. Older binaries cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing an old writer at the upgraded store.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer. Confirm `agenturm --version` reports **0.3.24**, then start a new cockpit.
