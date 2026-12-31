# Decision Home terminal acceptance archive (automated PTY only)

- Ticket / owner: `agenturm-8gr.27 (E1)`
- Pinned candidate source SHA: `b744c61f91d2d710d8725c60701812af5817dfcd` (`b744c61f`)
- Worktree HEAD at run: `b744c61f91d2d710d8725c60701812af5817dfcd`
- Candidate Rust sources match pinned base: `True`
- Harness script: `scripts/usability/decision_acceptance.py` · SHA-256 `3a57428c114ffe184d758e830e8e4b0361023b76aded5ccafa214940679dfc76`
- Binary: `/tmp/opencode/agenturm-8gr-target-integration/debug`
- `agenturm` SHA-256: `c1ab4c0636c9ec9620c2a74e2cc10527da45f962dd58dc9fbb7dca29659f5d51`
- `agenturm` version: `agenturm 0.3.32`
- Generated at UTC: `2026-12-30T19:03:26Z`
- Evidence class: **automated_synthetic_pty_harness** (not human/live)
- Archive key: `b744c61f-automated-pty`

## Evidence boundary

This archive is automated synthetic PTY replay on fresh disposable homes. It is not
human evidence and not live/native qualification. Human results are explicitly
`not_run` with `0` participants; no human
timings or answers are recorded. No operator database, native transcript, real archive,
network, tmux or live runtime was opened or claimed.

## Suite results

| Suite | Total | Passed | Failed | Environment |
| --- | ---: | ---: | ---: | --- |
| `decision_home_journey_matrix` | 42 | 42 | 0 | default decision-first Home on fresh synthetic homes |
| `classic_baseline_control` | 12 | 12 | 0 | classic fallback via AGENTURM_CLASSIC_HOME=1 (legacy opt-in arm uses AGENTURM_EVIDENCE_INBOX=1 through cockpit_pty --evidence-inbox) |
| `er12_cockpit_regression` | 54 | 54 | 0 | AGENTURM_CLASSIC_HOME=1 for classic Agents/cockpit routes; review_inbox story uses AGENTURM_EVIDENCE_INBOX=1 via --evidence-inbox |
| `acceptance_routes` | 24 | 24 | 0 | default decision-first Home, classic fallback AGENTURM_CLASSIC_HOME=1, and legacy opt-in AGENTURM_EVIDENCE_INBOX=1 (through cockpit_pty --evidence-inbox) |

Overall: **132/132 rows passed**, 0 failed; gate status **PASS**.

## Acceptance gates

| Gate | Required | Observed violations |
| --- | ---: | ---: |
| `wrong_owner_jumps` | 0 | 0 |
| `false_verified_outcomes` | 0 | 0 |
| `broken_back` | 0 | 0 |
| `hidden_verification_gaps` | 0 | 0 |
| `raw_id_leaks_in_ordinary_views` | 0 | 0 |
| other route gates | 0 | 0 |

## Sanitized failures

None.

## Acceptance route coverage (automated)

- `wrong_revision_return_back` · 60x18 normal: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 60x18 normal: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 60x18 normal: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 60x18 normal: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs
- `wrong_revision_return_back` · 60x18 monochrome: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 60x18 monochrome: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 60x18 monochrome: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 60x18 monochrome: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs
- `wrong_revision_return_back` · 80x24 normal: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 80x24 normal: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 80x24 normal: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 80x24 normal: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs
- `wrong_revision_return_back` · 80x24 monochrome: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 80x24 monochrome: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 80x24 monochrome: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 80x24 monochrome: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs
- `wrong_revision_return_back` · 120x30 normal: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 120x30 normal: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 120x30 normal: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 120x30 normal: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs
- `wrong_revision_return_back` · 120x30 monochrome: wrong-revision pass shown as Review needed/Later change warning (not approval or exact recorded-revision pass); exact Pi/Codex owner selection and Esc restore both owners; wait return uses saved-evidence fallback without a live claim; no raw IDs; state unchanged
- `recovery_back` · 120x30 monochrome: recovered attempt keeps failed then passing attempts in order; detail never claims current worktree/approval; Esc restores the exact owner without raw IDs
- `classic_prompts_failures_chronology_back` · 120x30 monochrome: classic fallback P prompt reader shows ordinary prompt without raw IDs; N failures and Ctrl+R fail->pass->later-edit chronology keep order/write-unverified/no-current-worktree; Esc and key 1 restore classic Agents
- `legacy_opt_in_back` · 120x30 monochrome: AGENTURM_EVIDENCE_INBOX=1 opens the one human queue, keeps same-title owner context, opens the exact run detail, and Esc returns list then classic Agents without raw IDs

## Sanitized step archive

Per-step keyboard sequences and sanitized terminal screens for every acceptance route
row are stored in `scripts/usability/decision_acceptance.json` under
`suites.acceptance_routes.rows[].steps` (canaries, fixture references, raw IDs and
paths redacted). Failures are stored both in `failures` and in their suite rows.

## Limitations

- Automated synthetic PTY replay only (Linux + pyte, 60x18/80x24/120x30, normal and monochrome); not a desktop/macOS/native terminal run.
- No human participants, human timings, human answers, productivity claim or voluntary-use observation; human gate remains unrun.
- No live runtime, native transcript, real archive, operator database, network, tmux or live terminal handoff qualification; every home is disposable synthetic metadata.
- Screens archive pyte-rendered text from the candidate binary; other terminal font/wrap implementations are not covered.
- Raw references and fixture canaries are redacted from archived screens/failures; technical provenance was asserted only behind explicit '#' receipt hops in the existing matrix.

## Reproduction

```sh
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_acceptance.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug \
  --output-json scripts/usability/decision_acceptance.json \
  --output-md scripts/usability/decision_acceptance.md

python3 -B scripts/usability/decision_acceptance.py --self-check
```

Internal suites also replay:

```sh
UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_journeys_home.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug

AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/decision_journeys_home.py --control \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug

AGENTURM_CLASSIC_HOME=1 UV_OFFLINE=1 uv run --no-project --with pyte==0.8.2 python -B \
  scripts/usability/er12_pty_matrix.py \
  --bin-dir /tmp/opencode/agenturm-8gr-target-integration/debug
```

## Wiring diff

none: only new scripts/usability/decision_acceptance.py and its decision_acceptance.json/.md archive outputs are owned; no shared roots, existing harness scripts or production code changed
