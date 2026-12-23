# Local prompt history

In the live local cockpit, open **Prompts** (or press **P** from the agent list).
The latest request opens automatically; use **[** and **]** to browse between
prompts. User prompt text opens without an approval step, including when that
source had a content grant revoked earlier. Tool inputs/results, commands,
edits, telemetry and evaluations keep their separate permissions. Native prompt
reading is available on Linux and macOS.

The prompt reader stays open until you close it or choose another prompt. There
is no display timeout or acknowledgement step. Prompt text is read from the
existing native source or the configured third-party provider's pinned source
file and is not copied elsewhere or sent off the machine.
Exact source, session/worker, event, revision and retained-history checks still
apply so the selected prompt cannot silently become a different one. The reader
sanitizes terminal control characters and enforces a size limit, but does not
try to guess which text looks like a secret.

`agenturm content revoke --db <history.sqlite> --source-id <source-id>` still
revokes private-content access for that source, such as tool payloads. It does
not disable local prompt reading or erase retained history or the native agent's
logs. Protect native logs, the local database and backups as sensitive files.
Retention is logical deletion, not secure erasure.

[Self-contained HTML](default-prompt-history.html) · [Privacy](privacy.md)
