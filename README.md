# Agenturm

<p align="center">
  <strong>Inspect your agents’ work. Run by run.</strong><br />
  A local coding-agent review inbox for the work between a prompt and a result.
</p>

<p align="center">
  <a href="https://github.com/abhishekash/agenturm/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/abhishekash/agenturm/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/abhishekash/agenturm/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/abhishekash/agenturm"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

Agenturm opens on the **classic Agents roster**: inspect supported coding-agent sessions and OpenTelemetry data in one keyboard-driven view, follow the recorded work for a run, and review the evidence behind a reported result.

An optional decision-first Home is available with `AGENTURM_DECISION_HOME=1`. When enabled, it answers three questions from retained local evidence:

- **Who needs me?** `Needs a response` leads with recorded requests waiting for your reply. Running, review and recently finished work stay in their own sections, and capture coverage gaps stay under their own filter.
- **What changed?** `While away` compares the loaded page with your last review baseline. Press `w` to inspect waiting, finished, recovered and verification-gap changes; `m` marks displayed changes reviewed; `u` undoes the latest review. Opening Home does not clear changes.
- **What should I check?** `Enter` opens a decision review that leads with the plain-language status, reason and recorded time, then shows recovery, missing cause, recommended check, check timing beside artifact linkage and the one safe next action. `#` reveals technical provenance only when you ask for it.

**Agenturm is a local review inbox, not an agent orchestrator or CI service.** It does not steer conversations, approve actions, answer requests, execute resume commands, rerun tests or checks, or verify your current checkout. Keep using each agent in its own terminal; open Agenturm alongside it. See [what finished means](#what-finished-means) and [scope and non-claims](#scope-and-non-claims).

<p align="center">
  <img src="https://raw.githubusercontent.com/abhishekash/abhishekash/main/assets/agenturm-demo.gif" alt="Agenturm terminal walkthrough using synthetic agent-session records" width="960" />
</p>

<p align="center"><sub>Real terminal UI · synthetic records · no visitor or local machine data in the demo</sub></p>

<p align="center"><a href="https://www.agenturm.dev/#demo">Explore the interactive walkthrough</a> · <a href="docs/cockpit-visual-system.html">See the current cockpit frames</a></p>

## What finished means

`Recently finished` is a narrow, retained-evidence label: a completed run with a recorded passing check or a passing verdict for the recorded revision, with no later-change warning. It does not mean the work is correct, the present checkout passes, or a release is ready.

Completed work that needs judgment stays under `Ready for review`: a check that passed before a later reported change, a recorded failed check or tool action, and unknown or partial verification. `Retained evidence only · checkout not verified` is shown in the run detail. A recorded pass describes the recorded revision only; `current_worktree_verified` is always false.

## Get started

### Install

**macOS (Apple Silicon) or Linux:**

```sh
curl -fsSL https://www.agenturm.dev/install.sh | bash
```

Or install with Homebrew:

```sh
brew install abhishekash/tap/agenturm
```

### Open the review inbox

```sh
agenturm
```

Keep your coding agents running. Agenturm discovers supported local session records and opens the classic Agents roster by default from saved and live-collected history. It does not create demo sessions or require an account or API key for local inspection.

To open the opt-in decision-first Home instead:

```sh
AGENTURM_DECISION_HOME=1 agenturm
```

For a saved archive with the opt-in Home:

```sh
AGENTURM_DECISION_HOME=1 agenturm cockpit --db ./history.sqlite
```

To inspect one saved history file explicitly:

```sh
agenturm cockpit --db ./history.sqlite
```

An explicit `--db` path opens in saved-history mode: the header says `Saved history`, the first-use status says `Saved history only`, and live discovery, collection and local tracing setup are disabled for that launch. `R` reloads the saved page; it does not run collection.

On first use, a compact nonblocking privacy strip appears at the bottom (`Privacy · local history can contain private prompts and tool output · i details`). Press `i` for read-only privacy details; `Esc` or `i` closes them. There is no acknowledgement wall. On a first live launch, the optional `Local tracing` offer appears only after Home has presented useful status or rows; press `E` to enable, `S` to skip future prompts, or `Esc` to decide later. An explicit `--db` launch does not offer tracing setup.

**Supported release platforms:** Apple Silicon macOS 13 or newer; Linux x86-64 or ARM64 with glibc 2.39 or newer. Intel Macs, Rosetta, and native Windows are not currently supported.

See [installation and upgrade details](docs/install.md) if the command is not on your `PATH` or you need a custom install location.

### Decision Home keys at a glance (opt-in)

Press `?` or `F1` in the cockpit for the current keymap. These keys apply when the opt-in decision Home is open; classic Agents keeps its own keymap.

| Key | What it does |
| --- | --- |
| `↑`/`↓` or `j`/`k` | Move between runs |
| `Enter` | Open the selected run's decision review, or activate its advertised action; inside the review, activate the primary action |
| `Esc` | Close privacy details or technical references, return to Home with the same selection/filter/order, or leave Home for the classic Agents view |
| `w` | Open `View changes` when a `While away` summary is present |
| `m` | `Mark reviewed` the displayed while-away changes (or start tracking on a first visit); in the changes drill-down, mark the selected group or entry. `M` there marks all displayed changes. |
| `u` (also `U`) | `Undo` the latest review; the while-away summary returns |
| `R` (also `r`) | Refresh the loaded page from saved history; does not start collection |
| `f`, `0`–`4` | Cycle the filter; `0` All, `1` Needs you, `2` Review, `3` Working, `4` Capture |
| `#` | Show or hide technical references in the run detail; in the legacy opt-in inbox, toggle notes and references |
| `i` | Open read-only privacy details; `Esc` or `i` closes them |
| `?` or `F1`, `q` | Help; quit the cockpit |

### Classic default, decision Home opt-in, legacy opt-in and rollback

The local cockpit uses the classic Agents roster by default. The optional decision-first Home and the older legacy inbox remain explicit switches:

```sh
AGENTURM_DECISION_HOME=1 agenturm
AGENTURM_CLASSIC_HOME=1 agenturm
AGENTURM_EVIDENCE_INBOX=1 agenturm cockpit --db ./history.sqlite
```

- `AGENTURM_DECISION_HOME=1` opts into the decision-first Home for that launch.
- `AGENTURM_CLASSIC_HOME=1` remains as an explicit classic override and wins if both variables are set.
- `AGENTURM_EVIDENCE_INBOX=1` opens the older opt-in review inbox; if both legacy and decision switches are set, the legacy inbox takes precedence at startup.
- Accepted truthy values for these switches are `1`, `true`, `TRUE` and `yes`.
- Remote attach (`--endpoint`) and broker cockpit clients keep the classic Agents view and their limited metadata reader.

Rollback is local and immediate:

1. Launch normally for classic Agents, or unset `AGENTURM_DECISION_HOME`; pressing `Esc` from the opt-in decision Home also returns to the classic Agents view in the same session.
2. No schema migration, database content change, retention policy change, content grant or saved preference is required. Existing history stays readable.
3. If you installed a newer binary separately, launch the previous binary against the same history database; it needs no inbox migration.
4. `Mark reviewed` and the while-away baseline are stored in private local sidecar files beside the history database (`<history>.decision_visits.json` and `<history>.decision_bookmarks.sqlite`). They hold bounded exact-identity review metadata, counts and timestamps, never prompt, command, path or payload text. Leaving them in place preserves your reviewed baseline; keep them with the database as sensitive project metadata.
5. Remove only disposable synthetic scratch directories created for a test. Never delete a real history database, native transcript, sidecar file you still need, or another user's files as part of rollback.

## What it can inspect

| Source | How it connects |
| --- | --- |
| Codex, Claude Code, Kiro, OpenCode, and Pi | Discovers supported local session records. OpenCode’s local database is read-only. |
| OpenTelemetry-instrumented processes | Sends traces, logs, and metrics to Agenturm’s local OTLP/HTTP receiver. |

The opt-in decision Home reads a bounded saved-history page: at most **24 sessions**, **500 observations per session**, and **128 owner rows** per page. Truncated pages, source read failures and partial coverage are marked `Partial history` or shown as their own coverage state; a missing row is not proof that an event did not happen. Rows say `not recorded` when metadata did not capture a path, command, exit code or argument instead of guessing. Ordinary rows never show raw source, session, worker or event identifiers; `#` in the run detail reveals exact references only on request.

The available detail depends on each runtime, its configuration, and the retained records. For process telemetry, the process must already use an OpenTelemetry SDK and exporter; Agenturm does not inject instrumentation. See [usage](docs/usage.md) ([offline HTML](docs/usage.html)) and [receiver setup](docs/receiver.md).

**Runtime compatibility:** read the [R2 runtime compatibility matrix](docs/reviews/decision-compatibility.md) ([offline HTML](docs/reviews/decision-compatibility.html)) before relying on a provider-specific detail. It is a metadata-only report with **0 live-qualified** cells for both release 0.3.32 and the candidate; most cells are `unknown` or `synthetic-only`, some are `unsupported`, and Kiro native permission capture is unrun. Synthetic fixtures are never live qualification and do not imply every runtime or version is supported.

## Bring telemetry from a process

Run an already-instrumented program through Agenturm’s local receiver:

```sh
agenturm run \
  --db ./history.sqlite \
  --source-id otlp.example \
  -- ./your-agent
```

Agenturm configures the standard OTLP/HTTP environment variables for the selected process and stores received data in SQLite. The program still needs its own OpenTelemetry SDK and OTLP exporter. The receiver inspects **structural** OTLP traces, logs and metrics (a narrow span projection); payload and log text capture require separate explicit permission and a token. To connect an existing process to a receiver you manage, see the [receiver guide](docs/receiver.md).

## Inspect and hand off

The terminal cockpit is the starting point. For automation, exports, and explicit scopes, the CLI can produce a review from stored evidence without running the agent or its checks:

```sh
agenturm review \
  --db ./history.sqlite \
  --harness-id <source-id> \
  --session-id <session-id> \
  --turn-id <turn-id> \
  --format markdown
```

Reviews can distinguish a producer’s completion message from recorded command results, show later edits, and disclose incomplete coverage. They describe captured evidence; they do not certify the current worktree or independently attest that a command ran. See the [changelog](CHANGELOG.md) for recent capabilities and [release notes](docs/releases/) for versioned changes.

Evaluation support imports existing results files for inspection (`agenturm import-evals --file results.json --db ./history.sqlite --source-id otlp.example`, then `agenturm evals ...`). It does not execute experiments or evaluations. See the [evidence review operator guide](docs/usability/evidence-review-operator-guide.md) for local review limits and the [human trial protocol](docs/usability/decision-trial.md) (not run; blank scorecard).

For an agent reading an existing archive, use the repository skill [agenturm-inspect](.agents/skills/agenturm-inspect/SKILL.md). It resolves exact owners, pages through recorded tool activity, and keeps references separate from the human explanation. See [session names in the roster](docs/usability/session-names.html) for native names and how to label an unnamed session, the [cockpit filter guide](docs/usability/filters.html) for Today, states and search scope, and the [terminal usability audit](docs/usability/results.html) for tested panels and known gaps.

## Scope and non-claims

- **No automatic instrumentation or agent control.** Agenturm does not inject an SDK, modify an agent’s logic, launch or steer agents, approve or answer requests, execute a copied resume command, or rerun checks and tests.
- **No experiment execution.** Evaluation imports only read existing result files into local history for inspection; no experiment, evaluation or benchmark is run by Agenturm.
- **No CI substitute.** Recorded checks, receipts and decision verdicts describe retained evidence for a recorded revision. They do not run CI, block merges, certify the present worktree or certify a release.
- **No productivity claim.** Human value is unmeasured; the blinded human trial is not run. Automated PTY stories, fixture checks and synthetic qualification reports are not human evidence and do not establish time savings, adoption or a default-change justification.
- **Local, loopback-only data.** Normal storage is local SQLite; the receiver accepts loopback listeners only; local inspection needs no Agenturm account or API key.

## Local by default, privacy and safe sharing

Session records and telemetry can contain prompts, commands, file paths, tool inputs, and results. Treat the local database, exports, backups and review sidecars as sensitive project data.

- The normal workflow stores data in local SQLite; the receiver accepts loopback listeners only. Local inspection does not require an Agenturm account or API key.
- **First-use access:** the compact privacy strip is nonblocking, and `i` opens read-only details that change no settings, grants or capture. On Linux and macOS, local prompt history opens without an enable step, timeout or display acknowledgement; prompt reading is bounded and terminal-sanitized, not heuristically secret-filtered.
- **Revocation limits:** `agenturm content revoke --db ./history.sqlite --source-id <source-id>` blocks tool payloads for that source. It does **not** disable local prompt reading on Linux or macOS, and it erases neither native logs nor retained history. Tool payloads, commands, edits, telemetry and evaluations keep separate permissions; reading a preview or opening the inbox creates or widens no grant.
- **Retention:** managed collection retains evidence indefinitely until a retention limit or explicit cleanup removes it. Retention is logical deletion, not guaranteed secure erasure: deleted content may remain in SQLite free pages, journals, filesystem snapshots or backups. Inspect policy with `agenturm retention status --db ./history.sqlite`, preview with `agenturm storage cleanup --dry-run --db ./history.sqlite`, and back up the history and workspace before applying any cleanup token.
- **Safe sharing:** `x` opens an export privacy preview and creates no file until explicit confirmation. Exports include currently loaded selected evidence, not complete session history, can contain private recorded text, and are not an additional redaction pass. New files are owner-only and existing files are not overwritten. Review before sharing; screenshots can include task labels. The local `ui.json` preferences file stores only the selected theme (`AGENTURM_UI_PREFERENCES=0` disables persistence, including the review-visibility toggle).

Read [privacy and capture boundaries](docs/privacy.md) before sharing a database, export or backup. The local receiver is loopback-only; see the [receiver guide](docs/receiver.md) for authentication and payload-capture boundaries.

## Development

Agenturm is a Rust workspace. Install the toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml), then run from the repository root:

```sh
cargo run -p agenturm-app
```

Before submitting a change, run:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Crates are grouped by responsibility under `crates/`—applications, core contracts, domain, plugins, storage, and test support. Read the [workspace and plugin architecture guide](docs/rust-workspace-architecture.md) before adding a crate, and see [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidance.

## Documentation

- [Install and upgrade](docs/install.md)
- [Usage](docs/usage.md) · [Offline HTML](docs/usage.html)
- [Privacy and capture boundaries](docs/privacy.md)
- [Receiver, OTLP, migration, and retention](docs/receiver.md)
- [Runtime compatibility matrix (R2)](docs/reviews/decision-compatibility.md) · [Offline HTML](docs/reviews/decision-compatibility.html)
- [Evidence review operator guide](docs/usability/evidence-review-operator-guide.md)
- [Workspace and plugin architecture](docs/rust-workspace-architecture.md)
- [Changelog](CHANGELOG.md) · [Releases](https://github.com/abhishekash/agenturm/releases)

## License

Agenturm is released under the [MIT License](LICENSE).
