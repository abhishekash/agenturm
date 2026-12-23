# Privacy and capture boundaries

Agenturm is designed for local inspection. The Rust `serve-traces` receiver accepts loopback listen addresses only. Telemetry uses an owner-only database in the common Agenturm state directory; explicit database paths remain supported. Local tokens are owner-only regular files; `serve-traces` reads a token from `--token-file` when supplied and does not create token files. See [receiver setup](receiver.md).

## Native session discovery

On loopback receivers, the local monitor reads recent Codex, Claude Code, Pi, and Kiro session files and OpenCode's local SQLite database. It tails session files and opens the OpenCode database read-only. Initial file reads are bounded to recent files and a limited portion of each file; OpenCode discovery is bounded to 50 recent sessions, 30 assistant messages per session, 200 tool parts per message, and 100 todo items per session. Captured activity can include messages, task checklist text, shell commands, file paths and diffs, browser activity, tool inputs/results, and MCP arguments/results. OpenCode reasoning parts are excluded. Metadata-only mode keeps checklist counts and status but drops their text.

The local MCP inventory reads Codex `$CODEX_HOME/config.toml` and Claude `.claude.json` user-scope configuration by default. Other clients (Cursor, Gemini CLI, GitHub Copilot CLI, OpenCode, and VS Code) and other scopes are read only when the operator supplies an explicit `AGENTURM_MCP_CONFIG` manifest, which supports those clients and user, project, or system scopes. It does not inspect process working directories or contact running agents. It retains and returns only server names, client names, and configuration scope; command, argument, URL, header, and environment values are discarded and never sent to the receiver API. It does not launch or contact configured servers. Discovery is bounded: the manifest is at most 64 KiB with at most 16 sources, configuration files are at most 256 KiB, and the inventory keeps at most 256 names, with symlink and ownership checks on each file.

On Linux and macOS, host sampling records same-user host and process metadata as
stored `HostSample` observations for a `host.<label>` source. A sample includes
boot identity, hostname, platform, CPU, load and memory counters, and bounded rows
for recognized same-user agent processes: PID, parent PID, start identity,
runtime, state, resident memory, CPU ticks, and the basename of the process
working directory for recognized agent runtimes. Process arguments and
environments are not read, working-directory paths are discarded after taking
the bounded basename, and processes belonging to other users are skipped. Host
samples are retained evidence, not in-memory-only metadata. Host capture is
enabled explicitly by `agenturm host record` or by managed collection
configuration.

Hierarchy capture stores only opaque canonical identities, native session/worker IDs, relationship kind/state, and bounded provenance (adapter and record reference). It does not store spawn arguments, environments, sidecar descriptions, or extra transcript content. Metadata-only mode retains structural relationships when a session header or sidecar supplies them; it still omits task text, prompts, arguments, and outputs. Hidden approval-review relationships are filtered out of visible cockpit rows, counts, and exports.

Credential-shaped private text previews are withheld rather than redacted: a preview containing possible credential material is rejected, and content admission rejects or omits such host or plugin content instead of storing it. Private reasoning text, opaque encrypted reasoning, binary payloads, process environments, and credential files are excluded. Local prompt history is not heuristically filtered for secrets; the reader bounds size and sanitizes terminal controls only. Upstream schemas and truncation can leave gaps. Treat the local database as sensitive because normal agent activity may itself contain private project information.

The Rust CLI has no metadata-only switch for native session discovery and no flag to disable local session discovery. To limit new collection, configure explicit sources; changing collection settings does not erase content already stored. Private payload and log capture are separately opt-in: `serve-traces` requires both `--payload-scope` and an owner-only `--token-file` to capture payloads or log text, and native attention requires a token.

## Native prompt history

On Linux and macOS, opening Prompts reads user text from the existing native
source when requested. It does not create an additional transcript copy or send
prompt text off the machine. Prompt text may contain private project data or
secrets; the reader enforces size limits and sanitizes terminal controls, but
does not guess which text is sensitive. Native and configured third-party provider prompt readings are available on
Linux and macOS under the same grant-free, bounded and sanitized rules.

Prompt reading does not depend on content grants, including grants explicitly
revoked earlier. `agenturm content revoke --db <history.sqlite> --source-id
<source-id>` still revokes other private-content access for that source, such as
tool payloads, but does not disable local prompt reading or erase native logs or
stored history.

The Agents roster is metadata-only by default. On Linux and macOS, an operator can opt in
to first-request labels for native sessions that record no explicit name by
setting `AGENTURM_INFER_TASK_NAMES=1` before launching the cockpit. The first
user request then supplies one bounded line (at most 80 characters) as the task
label. That label is read from the existing native source and shown only in the
local cockpit and its explicit exports; it may appear in screenshots. Explicit
native names and saved task titles always win. Tool-payload, command, edit and
telemetry permissions remain separate.

Tool payloads, commands, edits, telemetry and evaluations keep their separate
permissions. Exact session/worker, committed-checkpoint, snapshot and
history-identity checks still apply to selected prompts. The reader stays open
until closed or another prompt is selected; there is no display timeout or
acknowledgement step. See the [full prompt access boundary](default-prompt-history.html).

## Local UI preferences and exports

The cockpit's local `ui.json` preferences file stores only the selected theme.
Set `AGENTURM_UI_PREFERENCES=0` to disable persistence, including the separate
review-visibility toggle. It does not save searches, session scope, active view,
filter flags, credentials, or selected evidence.

Pressing `x` opens an export privacy preview; no file is created until explicit
confirmation. Exports can contain private recorded content and are not an
additional redaction pass. They include currently loaded selected evidence, not
complete session history. New files are owner-only and existing files are not
overwritten. You control whether and where they are shared.

## Network and retention

`serve-traces` accepts only loopback listen addresses. Each request must carry a Host header matching the bound address or `localhost:<port>`, and browser Origin headers are rejected. Bearer authentication is required only when a token file is supplied; without a token, generic OTLP is accepted without authentication, so keep the listener loopback-only. Private payload/log capture and native attention require a token. Managed collection retains evidence indefinitely and reads native sources without modifying them. The local token is not a sandbox against other processes running as the same OS user. See [receiver setup](receiver.md).

Retention performs logical deletion, not guaranteed secure erasure. Deleted
content may remain in SQLite free pages, journals, filesystem snapshots, or
backups. Protect the database and its backups as sensitive files; a retention
setting is not a substitute for disk encryption or an appropriate disposal
policy.

Token totals reflect emitted telemetry and may include cached context. Costs remain unknown when the producer does not report them. Neither token nor cost totals should be treated as a billing statement.

## Attention and task continuity

Receiver databases have an opaque persistent receiver identifier. Older receivers
use an explicitly labeled endpoint namespace; credentials never enter that key.
The local `workflow.sqlite3` records incident identities, acknowledgements and
notification delivery claims independently from telemetry. Desktop notifications
omit prompt/command content and require opt-in. A seen request is not a native
approval. Initial inventory and stale capture do not generate fresh alerts.

Structured task briefs and decision versions remain user-owned local content in
additive tables in `tasks.sqlite3`. Notes are not automatically interpreted as
decisions. Explicitly copying an excerpt creates an editable unsaved draft;
metadata-only records do not provide content for excerpts. User notes, decisions,
source references and Git snapshots can contain sensitive information.
Review exports use the explicit frozen preview and existing owner-only,
no-overwrite export behavior. No new cloud service or model call is introduced.

Opt-in workflow-pattern diagnostics compute safe fingerprints and persist observations and source
references, without adding copies of raw tool arguments. They remain observations
about a bounded captured window, and do not trigger desktop alerts.

Workflow acknowledgements are retained for 90 days. Resolved unacknowledged
incident payloads and delivery claims are cleaned after 30 days; minimal generic
execution references supporting a valid acknowledgement remain for its 90-day
lifetime. Unresolved incidents do not expire automatically. Cleanup follows
these policies rather than deleting a pending native request.
