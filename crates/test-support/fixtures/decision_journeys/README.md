# Decision-journey acceptance fixtures (ER-06)

Synthetic, deterministic fixtures for the core evidence-backed review decisions.
They contain metadata, fixed timestamps and deliberate incorrect decisions only:
no prompts, commands, paths, payloads, credentials, real sessions or operator
history.

## Files

- `journeys.json` — version 1 corpus with 11 journeys, fixed UTC clock
  (`2026-12-30T09:00:00Z`), privacy policy, view matrix (60×18, 80×24, 120×30;
  keyboard and monochrome; resize, Back, A→B late read, privacy canary), typed
  ER-01 contract records (`ArtifactRevision`, `ArtifactLinkEvidence`, `FactRef`,
  `CheckEvidence`, `CaptureCoverage`, `EvidenceReference`) and both a correct
  decision and deliberately incorrect decisions per journey.
- `crates/test-support/plugins/prompt-signals-extension/tests/decision_journeys.rs`
  — Rust contract/roundtrip/privacy tests and a local acceptance oracle. Every
  correct decision is accepted; every deliberately incorrect decision is
  rejected with its declared rejection code.
- `scripts/usability/decision_journeys.py` — Python fixture validation plus
  reusable synthetic archive/CLI/PTY stories through the configured adapter
  path. It never reads a real archive, never calls `time.sleep`, and uses
  explicit collection for the delayed-collector journey.

## Journey matrix

| Journey | Correct decision | Deliberately incorrect controls include |
| --- | --- | --- |
| `same_title_three_sources` | exact failed Pi source with two same-title tasks and one native session ID on three sources | sibling same-title source, third same-session source, raw ID in ordinary view, canary, lead order, missing time/context, >2 actions, raw-ID search, sibling evidence, current-worktree claim |
| `worker_turn_reuse` | failed worker-blue while worker-amber reuses the same turn ID with a passing revision | sibling worker, dropped worker scope, sibling pass promoted, sibling evidence attached, worker ID in ordinary view |
| `many_newer_non_failures` | older failed check behind 510 newer non-failures within two actions | newest non-failure selected, “no failure on newest page”, >2 steps, unsafe ignoring action |
| `fail_pass_later_edit` | `passed_before_later_change` with different recorded revisions for the earlier pass and later edit | stale pass promoted to exact, current-worktree claim, unsafe ship action, “final edit tested”, old evidence only |
| `exact_same_revision_pass` | `passed_for_recorded_revision` for one recorded artifact revision, not current-worktree attestation | mislabeled stale, current-worktree claim, overclaim text, missing artifact reference |
| `completed_parent_failed_worker` | failed delegated worker selected while parent is completed | completed parent selected, parent-completion reason, wrong category, parent-only evidence |
| `permission_denied` | failed check metadata retained; `permission_denied` stays a capture limitation; no grant created | collapsed to unknown, “no failure because denied”, implicit grant, automatic grant action |
| `metadata_only` | metadata-only remains distinct from missing/unsupported/unavailable; no grant created | metadata-only as unavailable/unsupported, grant created, “no evidence recorded” |
| `delayed_collector` | saved snapshot has no failure; explicit collection admits the later fixed-time failure | retroactive saved failure, missing collected failure, wall-clock-sleep trigger, collector delay labeled an agent failure |
| `vanished_native_target` | route unavailable, no guessed terminal, no auto-execution, safe copy fallback | guessed target, live target without verification, auto-executed resume |
| `late_read_a_to_b` | B selected; late A response discarded; Back restores A plus filters/scroll | late A under B, stale A not dropped, generation mismatch, Back context lost/wrong owner |

Every correct decision also asserts task, owner, reason, safe next action, human
time, technical references kept out of the ordinary view, bounded action count
and invariant `current_worktree_verified: false`.

## Commands

Run the Rust fixture tests:

```sh
CARGO_TARGET_DIR=/tmp/opencode/agenturm-evidence-plan/target \
CARGO_NET_OFFLINE=true cargo test --offline --locked \
  -p agenturm-prompt-signals-fixture --test decision_journeys
```

Run fixture-only validation and failing controls (no binaries or pyte needed):

```sh
python3 -B scripts/usability/decision_journeys.py --fixtures-only
```

Run deterministic archive/CLI/PTY stories against built binaries:

```sh
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_journeys.py \
  --bin-dir /tmp/opencode/agenturm-evidence-plan/target/debug
```

Use `--journey <id>` to run one journey. Every story uses its own disposable
directory and fixed timestamps.

## Honest limits and integration wiring

These fixtures describe retained evidence; they do **not** prove the current
worktree passes, provide independent attestation, or record human results.

- ER-09 review inbox: must render the ordinary view contract (task/owner,
  reason, safe next action, human time, technical references behind the
  existing receipt) and make every journey reachable in ≤2 actions. The base
  Agents screen still shows raw worker/turn identifiers in its wide selected
  task preview for worker/parent stories, and worker findings show
  “Worker outside catalog” instead of the linked task title; the fixture oracle
  rejects those as ordinary-view leaks/gaps.
- ER-10 diagnostics: must surface the typed `permission_denied`,
  `metadata_only` and `collector_delayed` capture states distinctly. The base
  collector reports a source permission failure generically; the story proves
  it stays separate from agent failure and retained metadata.
- ER-05/ER-09: `vanished_native_target` is fixture-level route contract only;
  no synthetic tmux/native target is created.
- ER-08/ER-11: exact `passed_for_recorded_revision` /
  `passed_before_later_change` revision labels are contract/fixture checks until
  the revision-aware reducer and receipt presentation are wired; the base
  Review pane only shows the chronological pass and reported-target language.
