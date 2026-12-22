# Session names in the Agents roster

On Linux and macOS, the **Task** column uses a linked, operator-saved task title first. Without one, Agenturm looks for a native session name for that exact source and session. For example, a Pi session named **Fix tax rounding** and an OpenCode session titled **Check refunds** appear under those names, even if both providers use the same session ID.

## Where a name comes from

- **Pi:** The last committed `session_info.name` for the session (and the exact worker, if present). A later empty name clears an earlier name. An available, verified header `cwd` supplies the project, not the title. With `AGENTURM_INFER_TASK_NAMES=1`, a session without an explicit name uses one bounded, single-line label from its first user request; conversational lead-ins such as “are there” and trailing question marks are removed for display.
- **OpenCode:** The `title` on the matching `session_v2` row; `directory` supplies the project. A generated slug, message body or tool argument isn't a substitute. An older schema without a title can still supply a recorded directory. A title is still shown after the database advanced beyond the collection checkpoint when the retained history proves the exact session and the database file identity is unchanged.
- **Codex and Claude Code:** Existing verified native title and nickname readers still apply. A provider display name, like **Pi**, is not a session name. With `AGENTURM_INFER_TASK_NAMES=1`, a Claude session or worker without an explicit title uses its first real user request, with instruction/environment envelopes skipped. Codex keeps native thread names and nicknames.

## Reading the cockpit header and last state

The version beside **Agenturm command center** is the version of the executable running this terminal, the same one it prints with `--version`. It also appears in **Home** and in **? Help** when there's room. Installing another binary doesn't change an open cockpit; quit and relaunch the intended one.

In **Agents**, **Last state** shows an open approval or input request first. If request history is incomplete but the session reported a lifecycle, the row can still say **Running** or **Completed**. The selected task labels that fact **Last reported**. It does not mean the agent is working now, has no open requests, or is ready for review. With no recognized state, the cell shows a muted **—**, and the selected task shows just the agent on that line. A tool call that succeeded does not fill in a missing session outcome.

A running lifecycle with no recorded activity for more than two hours is shown as a muted **Running**, not **Working**, and is excluded from the **Working** count. Ten-day-old rows cannot claim current work merely because their last lifecycle said running.

**Updated** uses the native source's last-update clock when it exposes one — OpenCode's `session_v2.time_updated`, the Codex thread state, or the Claude/Pi transcript mtime. That keeps an actively written session visibly current while its message backlog is still being ingested. **Recent activity** in **Selected task** remains the last recorded observation, so a large backfill can still lag there.

## What changes on screen

In **Agents**, press **O** for **History** to include older sessions. These are examples from a synthetic archive, not titles taken from a user's prompts:

| Case | Previously, first line of Task | Now, first line of Task |
| --- | --- | --- |
| OpenCode is rescanning messages; this session was admitted on an earlier pass | OpenCode session | Check refunds |
| OpenCode advanced its database after the collection checkpoint | OpenCode session | Check refunds |
| Unnamed Pi session with an explicitly failed test check | Pi session · storefront | Pi session · storefront |
| Unnamed Pi session, first-request labels enabled | Pi session · storefront | Fix tax rounding |
| First-request label phrased as a question | Pi session · storefront | Uncommitted changes in main |
| No verified name or usable recent action | Pi session · storefront | Pi session · storefront |

**Last:** describes recorded work, not the task's name or the outcome of the whole session. It appears under **Recent activity** in **Selected task**; the roster itself stays one line. Press **/** and type an action or result such as **tests failed** to filter by that recorded activity even when it is not displayed. An open request keeps priority over its owner's activity. The **Updated** column is the row's recency, not necessarily the time of the specific action.

Every task row is one line, capped at 64 cells; the full title is in **Selected task**. Agent name, role, project, permissions, open requests, failures and recent activity live in the selected-task pane and the **Last state** column. Empty state buckets such as **Inactive 0** are omitted; **Tab** and the command palette still reach them.

Captions use only admitted structural events for the exact source, session and worker: for example, **File operation succeeded** does not say which file was touched, or whether it was written. A later reported change supersedes an earlier check. Lookup is bounded: beyond the newest 256 observations overall, the local reader can sample the last 24 session observations for up to 32 otherwise unnamed rows on a page. No caption does **not** mean no work happened.

Otherwise identical unnamed rows get short numbers rather than timestamps in the title. The wide **Selected task** panel says **Session name unavailable** when Agenturm has no usable name; that does not mean the native session was definitely never named.

**Name it in Pi:** In the Pi session itself, enter a command such as `/name Fix tax rounding`. Once Agenturm collects that name, it replaces the fallback without needing a saved task.

**Give an unnamed session an Agenturm-only title:** Select its row, press **b** (Saved tasks), then **n** (new task linked to the selection). Type a title and press **Ctrl+S**. This names the session in Agenturm, not in the native application. Use a session row: a link limited to a worker or turn does not name its whole session. To read the prompt yourself instead, press **P** on the row.

**Opt in to first-request labels:** Agenturm does not use prompt text as a title by default. Set `AGENTURM_INFER_TASK_NAMES=1` before launching the cockpit to name sessions that have no explicit native title from their first user request. The label is one bounded line of at most 80 characters, read from the existing native source. It may therefore show private project text or secrets in the roster, exports and screenshots. Explicit names and saved titles still win, and turning the option off returns every row to metadata-only naming.

## Why a native name can be unavailable

Names are read-only display metadata, not new observations stored in the archive. The local history must still match its configured, pinned source and committed collection checkpoint. A detached backup, a moved or replaced source, a rename not yet collected, an unsupported format, or an unsafe title may have no usable transcript-derived name. No migration or reimport is required for an existing compatible checkpoint.

Codex keeps thread names, worker nicknames and workspaces in its read-only state database. Agenturm shows those labels for a retained Codex session when the native session ID matches and the database's recorded rollout path still derives the retained source ID, even after Codex has moved or deleted the original rollout. A mismatched path, unsafe label or changed history still withholds the label. The live rollout is still required for transcript-derived metadata; replacing it cannot lend a different session's header fields.

Pi verifies the committed prefix, with a 1 MiB line limit, a 16 MiB post-header limit per transcript, and a shared 32 MiB post-header budget per roster read (newest sources first). If the scan is too large, Agenturm can still use a verified header project and reports partial name coverage. OpenCode opens a read-only SQLite snapshot for the matching source and looks up indexed rows only. A sweep visits messages and parts before session rows. During that sweep, a session row not yet revisited can supply a title **only** if its session-level lifecycle event from this same database identity was already admitted for the exact owner at the roster's snapshot. The host checks membership, not event contents. A newly discovered message alone cannot supply that proof. Once the database has advanced beyond the checkpoint, a current title is still read by exact session ID when that retained membership proof and the same database file identity both hold. A replacement database must establish its own ownership; a different file identity withholds every label.

## Configured adapters and replay

A v2 collection's plugin catalog can optionally declare `"roster_format": "pi-session-info/1"` or `"roster_format": "opencode-session-v2/1"`. This selects an installed metadata reader; it neither executes code for display nor grants access to prompts or tool content. The two bundled harness IDs work with their existing catalogs. An unrecognized format supplies no native label; it does not disable collection. The local reader is qualified on Linux and macOS.

Run the regression on a synthetic archive with a Python interpreter that has `pyte==0.8.2`:

```sh
cargo build --locked --bin agenturm --bin agenturm-plugin-host --bin agenturm-pi-harness --bin agenturm-opencode-harness
fixture=crates/applications/agenturm-app/tests/fixtures/standalone_harness
cargo build --locked --manifest-path "$fixture/Cargo.toml" --target-dir target
python3 scripts/usability/roster_names.py --bin-dir target/debug --fixture-adapter target/debug/standalone-test-harness
```

The replay starts without saved task titles. It checks the terminal at 60×18, 80×24, and 120×36, including an independent configured adapter sharing the same native session ID. It also opens the no-argument cockpit on isolated follow roots. It checks the first line of an unnamed Pi row; naming it locally; OpenCode titles during a partial rescan versus a first admission; renames before and after collection; a replaced transcript and database; saved-title precedence; and an unknown label format. These are automated terminal checks, not a human usability study.
