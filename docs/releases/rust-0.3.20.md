# Agenturm Rust 0.3.20

## Read the task, not the session ID

The Agents roster now shows the name each harness already records. OpenCode uses the `session_v2` title even while OpenCode keeps writing its database. Claude Code uses its AI title or an explicit rename. Codex reads thread names and subagent nicknames for retained sessions outside the recent follow window. Pi uses the last committed `session_info.name`.

Native sessions without an explicit title can opt in to a first-request label. Set `AGENTURM_INFER_TASK_NAMES=1` before launching the cockpit. Pi and Claude then use one bounded, sanitized line from the first real user request; instruction and environment envelopes are skipped, conversational lead-ins and trailing question marks are removed. This reads local prompt text and may expose it in the roster and exports, so it is off by default.

Each task is one line. The full title, agent and role, project, open requests, failures, permissions and recent activity live in **Selected task**. Titles are capped at 64 cells, duplicate names use short session numbers instead of UTC timestamps, and empty state buckets are hidden. [Session names](https://github.com/abhishekash/agenturm/blob/rust-v0.3.20/docs/usability/session-names.md)

## Believe the timestamp

**Updated** now uses the native source clock when available: OpenCode `session_v2.time_updated`, the Codex thread state, or the Claude and Pi transcript modification time. An active session stays visibly current while its message backlog is still being ingested. **Recent activity** remains the last recorded observation and can lag behind a large backfill.

A running lifecycle with no recorded activity for more than two hours is shown as a muted **Running** and leaves the **Working** count. An old row cannot claim current work because its last lifecycle said running. A second cockpit retries the SQLite writer lease and resumes collection when the first window closes instead of staying read-only.

## Navigate large retained history

Sparse trace and MCP history projections now use partial indexes. An empty trace or MCP page no longer scans unrelated retained observations before it can return, and older keyset pages keep their exact snapshot. Workspace navigation shows its destination and loading panes immediately instead of leaving the roster in place for the whole read. The session inspector keeps its title, provider, project, recorded state and update age visible on narrow terminals.

## Upgrade

Quit older cockpits and stop older collectors. Back up history with the previous executable before opening it with 0.3.20:

```sh
agenturm backup --db /absolute/path/to/history.sqlite --bundle /absolute/path/to/new-backup
```

The first 0.3.20 writer upgrades history from schema 32 to 33. Older binaries cannot open the upgraded database. To go back, restore the pre-upgrade bundle to a new directory rather than pointing an old writer at the upgraded store.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer. Confirm `agenturm --version` reports **0.3.20**, then start a new cockpit.
