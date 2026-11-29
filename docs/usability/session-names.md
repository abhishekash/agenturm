# Session names in the Agents roster

On Linux, the **Task** column uses a linked, operator-saved task title first. Without one, Agenturm looks for a native session name for that exact source and session. For example, a Pi session named **Fix tax rounding** and an OpenCode session titled **Check refunds** appear under those names, even if both providers use the same session ID.

## Where a name comes from

- **Pi:** The last committed `session_info.name` for the session (and the exact worker, if present). A later empty name clears an earlier name. An available, verified header `cwd` supplies the project, not the title.
- **OpenCode:** The `title` on the matching `session_v2` row; `directory` supplies the project. A generated slug, message body or tool argument isn't a substitute. An older schema without a title can still supply a recorded directory.
- **Codex and Claude Code:** Existing verified native title and nickname readers still apply. A provider display name, like **Pi**, is not a session name.

If no name is available, the roster uses the provider and any recorded project. Otherwise identical unnamed rows get short numbers rather than timestamps in the title. The **Updated** column still shows recency. The wide **Selected task** panel says **Session name unavailable**; that means Agenturm has no usable name, not that the native session was definitely never named.

**Give an unnamed session a local title:** Select its row, press **b** (Saved tasks), then **n** (new task linked to the selection). Type a title and press **Ctrl+S**. This names the session in Agenturm, not in the native application. Use a session row: a link limited to a worker or turn does not name its whole session. To read the prompt yourself instead, press **P** on the row. Agenturm never silently uses that prompt as a title.

## Why a native name can be unavailable

Names are read-only display metadata, not new observations stored in the archive. The local history must still match its configured, pinned source and committed collection checkpoint. A detached backup, a moved or replaced source, a rename not yet collected, an unsupported format, or an unsafe title may have no usable native name. No migration or reimport is required for an existing compatible checkpoint.

Pi verifies the committed prefix, with a 1 MiB line limit, a 16 MiB post-header limit per transcript, and a shared 32 MiB post-header budget per roster read (newest sources first). If the scan is too large, Agenturm can still use a verified header project and reports partial name coverage. OpenCode opens one read-only SQLite snapshot for the matching source and looks up indexed rows only. If the database or its WAL no longer matches the committed signature, Agenturm withholds those labels until collection catches up.

## Configured adapters and replay

A v2 collection's plugin catalog can optionally declare `"roster_format": "pi-session-info/1"` or `"roster_format": "opencode-session-v2/1"`. This selects an installed metadata reader; it neither executes code for display nor grants access to prompts or tool content. The two bundled harness IDs work with their existing catalogs. An unrecognized format supplies no native label; it does not disable collection. Only the Linux local reader is qualified here.

Run the regression on a synthetic archive with a Python interpreter that has `pyte==0.8.2`:

```sh
cargo build --locked --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness --bin agenturm-opencode-harness
fixture=crates/applications/agenturm-app/tests/fixtures/standalone_harness
cargo build --locked --manifest-path "$fixture/Cargo.toml" --target-dir target
python3 scripts/usability/roster_names.py --bin-dir target/debug --fixture-adapter target/debug/standalone-test-harness
```

The replay starts without saved task titles. It checks the terminal at 60×18, 80×24, and 120×36, including an independent configured adapter sharing the same native session ID. It also opens the no-argument cockpit on isolated follow roots and exercises naming an unnamed row, renames before and after collection, a replaced transcript, saved-title precedence and an unknown label format. These are automated terminal checks, not a human usability study.
