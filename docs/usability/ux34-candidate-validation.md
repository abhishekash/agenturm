# UX34-17 candidate terminal usability and performance validation

**Verdict:** PASS on the required UX34 terminal workflows/checks; **no product-critical blocker found**. Non-blocking observations are listed for the orchestrator.

- **Candidate binary:** `/home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin/agenturm`
- **Candidate SHA-256:** `67ddf868a6ce70dc51984022a4c03c81ca38794b31e850d65167cea581f2dad8` (verified before runs)
- **Integration commit:** `f6405ea518b35100f2946fea06a34d09493496e0` (candidate product source built at `c6913ec8`; later commits are validation/key-probe scripts only)
- **Baseline binary:** `/home/abhishekash/abhi-codes/agentic/agenturm-ux33/repair739/candidate-bin/agenturm`
- **Baseline SHA-256:** `79baa7667142ca61a3d128ee250dc16c3d61f9c3d37d82d33b0d1be20a05d2f8`
- **Harness fixes commit:** `f6405ea518b35100f2946fea06a34d09493496e0` (reset fallback uses Shift+A; compact reply hint matches the current menu; see `scripts/usability/ux34_validate.py` and `ux34_keys.py`)
- **Artifact root:** `/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate-final/`
- **Synthetic-only:** all fixtures are disposable synthetic histories; no personal/operator history was read. Automated offscreen Linux VTE; not a human study.
- **Independent acceptance (UX34-18):** ACCEPT — independent reusable checks on frozen candidate `67ddf868…` total 1466 checks (1465 pass + 1 intended subtle-reviewed-marker observation); see `/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/acceptance-r3/acceptance-report.html`.

## Commands run

```sh
python3 scripts/usability/ux34_validate.py \
  --binary /home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin/agenturm \
  --expected-sha256 67ddf868a6ce70dc51984022a4c03c81ca38794b31e850d65167cea581f2dad8 \
  --out /home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate-final \
  --overwrite \
  --baseline-manifest /home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/baseline/manifest.json

python3 scripts/usability/ux34_keys.py \
  --bin-dir /home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin

python3 scripts/usability/ux34_input.py \
  --bin-dir /home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin

python3 scripts/usability/ux34_measure.py --binary <baseline> \
  --expected-sha256 79baa766... --out .../ux34/baseline \
  --label baseline --fixture ten-agent-review --size 120x36 --overwrite
python3 scripts/usability/ux34_measure.py --binary <candidate> \
  --expected-sha256 67ddf868... --out .../ux34/candidate-final \
  --label candidate --fixture ten-agent-review --size 120x36 --overwrite \
  --compare-to .../ux34/baseline/measure.json
```

`ux34_keys.py` and `ux34_input.py` outputs are saved under `candidate-final/key-scripts/`; measurement outputs are `candidate-final/measure.*` and `measure-comparison.json`.

## Coverage

- **11 scenarios:** 8 required workflows (`branch-cleanup-followup`, `completed-implementation`,
  `failed-verification`, `code-review-no-edits`, `research-no-checks`, `active-updating`,
  `delegated-worker-failure`, `long-reply-conclusion`) plus `ten-agent-review`,
  `permission-denied`, `revoked`.
- **4 sizes for every scenario:** 160x45, 120x36, 80x24, 60x18.
- **188 frames** captured (Agents, Agents-selected, full-screen Review, Activity, plus worker Review and permission modal), **0 errors**, **0 missing required frames**, all PNG/TXT hashes verified.
- **Wide split / compact Review:** at 160x45 and 120x36 the Agents frame is a persistent wide split with the Review pane beside the roster; at 80x24 and 60x18 Agents is compact and `Enter` opens full-screen Review. Full-screen Review is captured at all four sizes. Activity was captured for every scenario at every size.
- **297 key tests** executed at 80x24 across all scenarios (27 per scenario: Agents + Review sequences + quit), plus dedicated `ux34_keys.py`, `ux34_input.py`, and interactive checks.

## Pass/fail matrix

| Scenario | Agents/Review readable | Key/next action | Special validation | Result |
| --- | --- | --- | --- | --- |
| branch-cleanup-followup | REQUEST, FOLLOW-UP, AGENT REPORTED, OBSERVED WORK all present; 60x18 body needs scroll | `Next r Read agent reply`; `s Activity` | 1-action return, Activity all sizes | PASS |
| completed-implementation | Request, Agent reported, OBSERVED WORK Changes/Checks/Activity | `Next r Read agent reply` | 1-action return, Activity all sizes | PASS |
| failed-verification | Failed status, Agent reported, OBSERVED WORK Tests failed, NEEDS ATTENTION bullets | `Next Enter Open Activity · check` | Failed evidence 1 action at all sizes; 1-action return | PASS |
| code-review-no-edits | Request, Agent reported, OBSERVED WORK read succeeded; no edit/check row | `r Read agent reply` | 1-action return, Activity all sizes | PASS |
| research-no-checks | Request, exact answer, OBSERVED WORK read succeeded | `r Read agent reply` | 1-action return, Activity all sizes | PASS |
| active-updating | Agents WORKING / pytest started; Review running, Latest reply, OBSERVED WORK pytest started | `Next s Open Activity` | 1-action return, Activity all sizes | PASS (static snapshot) |
| delegated-worker-failure | Worker Review shows failed request/report/OBSERVED WORK/NEEDS ATTENTION; same-source ten-agent row nests `Delegated retry review › Worker retry failure Failed` | `Next s Inspect the failed turn's evidence` / worker `Enter Open Activity · check` | Worker Review all sizes; cross-source note below | PASS with cross-source observation |
| long-reply-conclusion | 9,994-byte reply; reader top shows excerpt/limit notice; reader bottom shows `Conclusion: Do not deploy this release.` | `r Read agent reply`; PgDn scroll | Conclusion visible after scroll at all sizes (3/3/8/14 scroll changes); scroll anchor `Section 39` preserved on resize | PASS |
| ten-agent-review | Header `3 need attention · 1 working · 6 completed`; filter counts `All 10 / Needs attention 3 / Working 1 / Completed 6`; 10 shown | Enter selects target; rapid Down/Up changes selection | Selection/filter preserved across 80/60/120 resize; 60x18 scroll reaches remaining rows | PASS |
| permission-denied | Review shows `Next Agent reply hidden · a Enable replies`; reply body/canary hidden | `a` opens `Agent reply access` modal; Esc closes | Modal open/close all sizes; canary false; 1-action return | PASS |
| revoked | Same concise hidden state; no reply body/canary | `a` modal; Esc closes | Modal all sizes; canary false; 1-action return | PASS |

## Rendered evidence inspected

Representative text frames were read at 160x45, 120x36, 80x24 and 60x18; PNGs were verified present/nonblank with dimensions/hashes in `manifest.json`.

- **Branch cleanup follow-up:** Review shows `REQUEST / Clean up all merged local branches...`, `FOLLOW-UP / Which remote branch did you keep, and why?`, `AGENT REPORTED / Kept release/2.4...`, `OBSERVED WORK / Activity read succeeded`; at 60x18 Down scroll reveals the report body.
- **Completed implementation:** `OBSERVED WORK` shows `Changes edit completed · change not confirmed`, `Checks pytest passed`, `Activity Tests passed`.
- **Failed verification:** Agents row `› Failed retry review ... Failed / cargo test failed · Turn failed`; Review shows `NEEDS ATTENTION • Turn failed • cargo test failed`; Activity shows selected `cargo test Failed`; failed evidence reached in one action at every size.
- **Code review/research:** Request, agent answer, and `OBSERVED WORK Activity read succeeded` with no fabricated edits/checks.
- **Active updating:** Agents `WORKING / Active retry migration / pytest started`; Review `running`, `AGENT REPORTED Latest reply`, `OBSERVED WORK Activity pytest started`, `Next s Open Activity`.
- **Delegated worker:** same-source ten-agent Agents shows `Delegated retry review › Worker retry failure Failed` under NEEDS ATTENTION and parent `Delegated retry review Completed`; worker Review shows failed pytest evidence.
- **Long reply:** reader top shows `[Truncated excerpt ...]`; the footer now says `Truncated excerpt · reader limit · open Activity for the full record` (no stale `Open Work log` wording). Scrolling reaches `Section 48` and `Conclusion: Do not deploy this release.` at every size.
- **Permission/revoked:** `Next Agent reply hidden · a Enable replies`; modal shows exact source, kind, status `Not shared · explicit approval required`, permits/revoke/grant; press `a` while hidden; no reply text/canary.
- **Ten-agent:** counts exactly match the fixture; 160x45/120x36 show all 10 rows, 80x24 shows 9 initially (10 shown), 60x18 shows 6 initially; Down scrolls to remaining completed rows.

## Keyboard validation

- **`ux34_validate.py` key suite:** 297 key tests, 0 errors. Enter opens Review all 11; Esc returns Agents preserving selection all 11; Tab opens Prompts on Review; `/` opens Search; Space marks reviewed; r opens reply reader / permission explanation; c Changes; s Activity; a permission modal; `?` Help; `Ctrl+P` palette; q quits all 11. Compact Agents `r` reports `Open Review with Enter to read agent replies` when no reply is visible locally; `a` means reply access; `A` resets roster filters.
- **Special checks:** rapid navigation changed selection (`Branch cleanup follow-up` -> `Retry configuration research`); search typing isolation kept literal `r s a q c ?` in the search field with no shortcuts/help/palette/reply/modal; first Esc left search-filter state and second Esc restored Agents; resize selection/filter preserved at 80x24, 60x18, 120x36; reply reader scroll anchor `Section 39` preserved across 120x36 -> 80x24 and conclusion remained reachable after resize; immediate Down during startup stayed usable and selected `Branch cleanup follow-up`.
- **`ux34_keys.py`:** exit 0 — `OK agents` (Up/Down, r route, search literal `q?rcsa `, Space review saved, c Changes/Esc, contextual help `/themes`, Ctrl+P `q?`, q quit), `OK overview-access-activity` (contextual help, r reader keys, granted modal q ownership, s Activity `/q?rcsa `, unauthorized concise hidden + r explanation + a modal Tab/Enter cancel + Enter approve + q quit), `OK review` (Ctrl+R, help search controls, s Activity, Esc, c Changes, q quit).
- **`ux34_input.py`:** exit 0 — roster search typing `gq4?:m`, resize `80x24->120x36->60x18->80x24` preserving query/selection, Activity search `gq4?pytest`, F1 help layering, Enter detail/Esc layering, back to roster, q.

## Responsiveness / idle work (ten-agent-review, 120x36)

| Metric | Baseline `79baa766…` | Candidate `67ddf868…` |
| --- | --- | --- |
| Cold Enter-to-visible-frame | 10.125 ms | 12.114 ms |
| Warm samples (3) | 9.825, 14.006, 15.093 ms | 10.334, 13.795, 9.622 ms |
| Warm range / median | 9.825–15.093 / 14.006 ms | 9.622–13.795 / 10.334 ms |
| Idle CPU % samples (3 x 1 s) | 0.986, 0.0, 0.0 (mean 0.329) | 2.97, 0.987, 0.988 (mean 1.648) |
| Idle RSS KiB min/median/max | 54,600 / 54,600 / 54,600 | 53,612 / 53,624 / 53,624 |

Method: automated offscreen Linux VTE; `perf_counter` around PTY Enter feed until first rendered text change; 1 cold sample after Agents ready + 3 warm repeats in same process after Esc restore; 4 ms poll; idle /proc CPU/RSS over three 1-second windows on one process. **Limits:** tiny sample only; no p95 or human-timing claim; host load/profile/fixture affect values; candidate's first idle window contains a 2.97% spike, so 3 s is insufficient to claim an idle-CPU regression. Key-to-visible ranges overlap; candidate RSS is ~1 MiB lower in this sample. JSON/MD/HTML: `baseline/measure.*` and `candidate-final/measure.*`.

## Product observations / issues for orchestrator

1. **Cross-source delegated worker attribution (non-blocking gap):** in same-source ten-agent fixture candidate nests `Delegated retry review › Worker retry failure Failed`; in the dedicated two-source `delegated-worker-failure` fixture Agents shows separate `Worker retry failure Failed` and `Delegated failure review Completed` rows, and the parent Review shows no worker-failure line. If cross-source parent/worker attribution is required, this is a gap; same-source attribution works.
2. **Long reply preview limit remains visible (documented limitation):** 9.8 KiB reply reader says `Truncated excerpt: showing verified beginning and ending; the middle is omitted. 9.8 KiB full reply; preview limit 8 KiB, source limit 16 KiB...` and the reader footer says `open Activity for the full record`. The required final conclusion `Do not deploy this release.` is reachable by real scrolling at all sizes; middle sections are omitted from the reader preview.
3. **Compact 60x18 vertical clipping (minor):** branch-cleanup Review initially shows only the `AGENT REPORTED` heading with the reply body below the fold; Down scroll reveals it. Failed-verification exact `cargo test Failed` is reachable in one action at 60x18 from the advertised Next action. Ten-agent shows 6 of 10 rows initially with `10 shown` and no explicit scroll hint on Agents footer (Down scroll works). Footer hints `↑↓ scroll` / `s Activity` are present where applicable.
4. **Search Esc layering (observed behavior, matches input contract):** first Esc leaves the literal query as a search filter (`first_escape_screen_kind=search`); second Esc clears it and restores Agents. `ux34_input.py` validates this layering.
5. **Stale dated fixture count (known non-blocking limit retained):** the classic filters replay (`scripts/usability/filters.py`) still has its recorded expectation where an old timestamped running row is counted under recorded outcomes but excluded from the current Working filter. The shared lifecycle quiet-work semantics were intentionally not changed; independent review records this as non-blocking.
6. **Harness fixes only after candidate build:** `ux34_keys.py` now expects the current compact reply hint `Open Review with Enter to read agent replies`; `ux34_validate.py` resets hidden roster filters with Shift+A (`A`) instead of lowercase `a` after the B2 key remap. Neither change touches product crates; frozen candidate SHA-256 remains `67ddf868…`.
