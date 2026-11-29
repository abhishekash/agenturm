# Agenturm Rust 0.3.18

## Find a session by what it was called or what it did

Open **Agents → History** with **O**. On Linux, a Pi session named **Fix tax rounding** or an OpenCode session titled **Check refunds** now appears under that name without a manually saved task. An existing saved task title still wins. OpenCode no longer drops a verified title just because its collector is rescanning messages. A replaced database or an uncollected change cannot supply that title.

If a session has no name, the first line can instead show **Last: Tests failed**, with the session label underneath. Press **/** to filter by the displayed action or result. The caption is evidence about a recorded action, not an invented task name or a verdict on the whole run. If neither a name nor a recent action can be verified, the row keeps its session label. Agenturm does not turn prompts, commands or tool output into titles.

## From a row to its evidence

- **All agents** remains the default. Press **:** and choose **Home** for the opt-in view of open requests, work and turns ready for review. From a request or exact-turn review, **g** opens permission history.
- Tool details put the recorded action, result and available target before technical IDs. Expanded operation details keep exact references behind **#**. Metric points show their recorded time in UTC, units and scope.
- The repository's **agenturm-inspect** skill can page through a chosen archive using public CLI JSON without confusing owners that share a native session ID.

The native Pi/OpenCode title readers are qualified for local Linux use. The terminal replays are automated checks, not a human usability or accessibility study. See the [session-name guide](https://github.com/abhishekash/agenturm/blob/rust-v0.3.18/docs/usability/session-names.md) and [audit results](https://github.com/abhishekash/agenturm/blob/rust-v0.3.18/docs/usability/results.md).

## Upgrade from 0.3.17

Quit older cockpits and stop older collectors. **Back up before the first 0.3.18 writer opens your history.** Using the old binary and a new destination:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

The stock 0.3.17 database uses schema 30; 0.3.18 upgrades it to 32. Saving the old executable alone is not a rollback: 0.3.17 cannot open the upgraded database. Keep the pre-upgrade bundle if you may need to restore it. Existing compatible collection checkpoints do not require reimport for the new labels.

Choose the archive for **Linux x86-64 or ARM64 (glibc 2.39+)** or **Apple Silicon (macOS 13+)**. Each has a SHA-256 checksum file. Intel Macs and Rosetta are not supported. After upgrading, `agenturm --version` should report `agenturm 0.3.18`; relaunch any open cockpit to use it.
