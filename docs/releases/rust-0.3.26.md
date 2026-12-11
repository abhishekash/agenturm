# Agenturm Rust 0.3.26

## Developer work log

Activity is now the **Work log**: a chronological, per-agent account of what the agent did, built only from retained evidence. Open an agent and press **s** (or **2** for all authorized sources) to read the user request, file operations and reported edits, commands and checks with their results, MCP calls, worker delegation, permission requests, pull requests and the turn outcome in order. Start and finish records for one operation appear as a single row, an unfinished operation stays **Started**, and a failed check stays attached to its operation without failing the turn.

Where retained metadata did not capture a path, command, directory, exit code or arguments, the row says **not captured** instead of guessing. Usage, cost, metric, host and trace records never appear in the log; they keep their own views. Press **Enter** for the selected operation's recorded detail, **/** to filter the loaded actions, **f** to cycle Files, Commands, Checks, MCP and Errors, **W** to scope the log to the main agent or one worker derived from the loaded page, and **#** to show technical references. Private edit and MCP payloads still load only through the existing grant reveal (**e**/**M**) for the exact selected operation, now with worker-exact proof: a worker's detail can never reveal the main agent's or a sibling worker's payload.

The same keys and pane ids as before keep working: **2** opens the log, **s** opens it in the session inspector, **]** and **[** page through older and newer retained pages, and **Enter**/**Esc** open and leave the selected operation without losing your place. Refreshing preserves the selected operation by identity.

## Upgrade

Quit older cockpits and stop older collectors before starting 0.3.26. Existing histories from Rust 0.3.20 through 0.3.26 use schema 33; no schema migration is required for this release. Confirm the new executable with `agenturm --version` before restarting collection.

Linux x86-64 and ARM64 require glibc 2.39 or newer. The Apple Silicon archive requires macOS 13 or newer.
