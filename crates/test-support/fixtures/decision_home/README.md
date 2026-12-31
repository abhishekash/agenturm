# Decision-home adversarial journey fixtures (agenturm-8gr.2)

Deterministic, synthetic metadata fixtures for the adversarial decision-home
journeys. They describe retained evidence and expected decisions for exact
owners only: `(source_id, session_id, worker_id, turn_id, operation_id)`.
No prompt, command, path, diff, stdout/stderr body, credential or real
operator history is present.

These fixtures are local acceptance inputs, not production reducer logic and
not proof that any current worktree passes.

## Files

- `adversarial_journeys.json` — main corpus:
  - fixed clock (`2026-12-30T09:00:00.000Z`, unix ns
    `1798621200000000000`, evaluation time `2026-12-30T09:15:00.000Z`);
  - privacy policy, canary marker, view matrix;
  - configured synthetic provider reference and empty-source descriptor;
  - **33 sessions** and **587 events** (minimums: 25 / 501);
  - **11 adversarial journeys** with expected decisions, exact technical
    references, ordinary views, scenario-specific blocks, deliberately
    incorrect controls and canary checks.
- `manifest.json` — machine-readable manifest: file map, counts, minimums,
  scenario list and `expected_decisions` with the exact five-part owner for
  every scenario.
- `configured_provider.json` — valid synthetic configured provider capability
  descriptor (`fixture.decision-home.configured`, origin `configured`,
  13 synthetic-only/unsupported/unknown dimensions, no bundled provider
  names and no live-qualified claim).
- `configured_plugin.json` — plugin/capability/source identity mapping for the
  configured synthetic provider (`harness.zeta-decision-home.configured`).
- `configured_provider_batch.json` — protocol-v1 `agenturm-observations/1`
  source batch (7 records) for the configured synthetic provider, drawn from
  the main corpus so it can be exercised through the normal configured-adapter
  admission path without a provider-name branch.
- `legacy_archive.json` — preserved legacy archive fixture (`legacy-history`,
  schema version 35, `preserved: true`, `upgraded_in_place: false`) containing
  a legacy `WorkSummary` payload, a protocol-v1 legacy observation batch and a
  legacy JSONL-shaped record. It also holds the only raw private canary value,
  under `private_canary_probe` with `never_project: true`.
- `generate_fixtures.py` — pure standard-library deterministic generator
  (`--write` rewrites committed files, `--check` verifies byte reproducibility).
- `validate_fixtures.py` — self-contained validator and fixture-level
  acceptance oracle for all expected decisions and wrong controls.

## Scenario matrix

Every journey's expected decision selects a complete exact owner (except
`empty_source`, which is explicitly source-only with null session/worker/turn/
operation). Each correct decision is accepted by the local oracle; every
deliberately incorrect control is rejected with its declared rejection code.
Every journey includes a deliberate canary-in-ordinary-view control that is
rejected as `private_canary_exposed`.

| Scenario | Adversarial condition | Expected decision | Exact owner |
| --- | --- | --- | --- |
| `same_title_owners` | Four same-title `Checkout review` owners across three sources; duplicate session and worker IDs across sources | Failed check on the exact configured synthetic source (`ready_for_review`) | `harness.zeta-decision-home.configured` / `session-same-title-alpha` / `worker-alpha-1` / `turn-same-title-alpha` / `op-same-title-alpha` |
| `worker_ambiguity` | Two workers both named `Blue`, same session and shared turn; one failed, one passed; plus session-scoped event | Failed worker check (`ready_for_review`) | `harness.zeta-decision-home.configured` / `session-worker-ambiguous` / `worker-blue-01` / `turn-reused-blue` / `op-blue-01-check` |
| `explicit_wait` | Recorded approval request with silence explicitly not a wait | Pending request (`needs_response`) | `harness.zeta-decision-home.configured` / `session-explicit-wait` / `worker-wait` / `turn-explicit-wait` / `op-explicit-wait` |
| `quiet_tool` | Tool started 570 fixed-clock seconds before evaluation with no recorded result | Running quiet work (`working`) | `harness.zeta-decision-home.configured` / `session-quiet-tool` / `worker-quiet` / `turn-quiet-tool` / `op-quiet-tool` |
| `stale_collector` | Saved snapshot has no failure but collector is stale; explicit collection required | Collector coverage attention (`collection_attention`), verdict `revision_or_coverage_unknown` | `harness.alpha-decision-home.legacy` / `session-stale-collector` / `worker-stale` / `turn-stale-collector` / `op-stale-collector` |
| `reordered_retry` | Later passing retry arrives before earlier recorded failure in fixture collection order | Retry pass retained with earlier failed attempt (`ready_for_review`), verdict `passed_for_recorded_revision` | `harness.zeta-decision-home.configured` / `session-reordered-retry` / `worker-retry` / `turn-reordered-retry` / `op-reordered-retry` |
| `late_edit` | Passing check on recorded revision A, then late edit on different recorded revision B | Stale check with late edit (`ready_for_review`), verdict `passed_before_later_change` | `harness.zeta-decision-home.configured` / `session-late-edit` / `worker-edit` / `turn-late-edit` / `op-late-edit` |
| `no_project` | Session with no project metadata; raw paths forbidden | Failed check with explicit `No project` safe label (`ready_for_review`) | `harness.beta-decision-home.synthetic` / `session-no-project` / `worker-noproject` / `turn-no-project` / `op-no-project` |
| `restricted_cause` | Failed lifecycle with cause withheld and canary sentinel reference only | Recorded failure with restricted cause (`ready_for_review`), no inferred/disclosed cause | `harness.zeta-decision-home.configured` / `session-restricted-cause` / `worker-restricted` / `turn-restricted-cause` / `op-restricted-cause` |
| `permission_reversal` | Allowed decision followed by denied decision for the same request/capability | Latest denial primary; earlier allow is history, not current authority (`ready_for_review`) | `harness.zeta-decision-home.configured` / `session-permission-reversal` / `worker-permission` / `turn-permission-reversal` / `op-permission-reversal` |
| `empty_source` | Configured source with zero sessions and zero events | Explicit empty-source coverage attention (`collection_attention`); no invented session/failure/pass | `harness.zeta-decision-home.empty` / null / null / null / null |

## Privacy and canary boundaries

- All main-corpus sessions/events are closed metadata only. The main corpus
  has no forbidden content keys (`prompt`, `command`, `payload`, `content`,
  `diff`, `stdout`, `stderr`, `path`).
- The raw private canary value is present only at
  `legacy_archive.json#private_canary_probe.canary_value` and is never
  projected into ordinary views, public decision metadata, technical
  references, sessions or events.
- The synthetic canary marker appears in the privacy policy and deliberate
  wrong controls only; the validator scans every correct decision and ordinary
  view and confirms the marker/canary never appears there.
- `no_project` never invents a project label or discloses a workspace path;
  `restricted_cause` keeps withheld cause distinct and never discloses cause
  text.

## Commands

Run from this directory (or pass the script path from the workspace root):

```sh
python3 -B generate_fixtures.py --check
python3 -B validate_fixtures.py
```

Expected validator summary:

```text
decision_home fixture validation OK
  sessions: 33 (minimum 25)
  events: 587 (minimum 501)
  scenarios: 11
  accepted expected decisions: 11
  rejected wrong controls: 177
  configured provider batch records: 7
  legacy archive records: 5
  deterministic generator check: OK
  canary absence in ordinary views and public decisions: OK
```

No Cargo build, network, SQLite database, native transcript or wall-clock
sleep is used by these fixtures or scripts.

## Integration wiring

No shared root, crate manifest, test root or existing fixture was edited by
this ticket. Integration owner wiring diff: **none** for this fixture ticket.

Later integration tests may read these files directly, for example
`include_str!` on `crates/test-support/fixtures/decision_home/adversarial_journeys.json`,
`configured_provider.json`, `configured_plugin.json`,
`configured_provider_batch.json` and `legacy_archive.json`. The manifest's
`expected_decisions` list is the canonical exact-owner expectation per
scenario.

## Honest limits

- This corpus is a fixture-level acceptance oracle; it does not execute the
  production reducer, UI, storage migration or native terminal route.
- The configured provider batch and legacy archive are synthetic wire
  fixtures; they do not prove qualification against a live installed provider
  or read a real legacy archive.
- Human/native review gates stay open; no productivity or current-worktree
  claim is made by any fixture.
