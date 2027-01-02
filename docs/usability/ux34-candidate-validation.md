# UX34-17 candidate terminal usability and performance validation

**Verdict:** PASS on the required UX34 terminal workflows/checks; **no product-critical blocker found**. Non-blocking observations are listed for the orchestrator.

- **Candidate binary:** `/home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin/agenturm`
- **Candidate SHA-256:** `5e9e904423a8de3d30d27797d35729b6d12b75f0558f1f65035d4a3f0d2527c9` (verified before runs)
- **Integration commit:** `03a56747376dfd0d15c3dc822433b7b865e0eec2`
- **Baseline binary:** `/home/abhishekash/abhi-codes/agentic/agenturm-ux33/repair739/candidate-bin/agenturm`
- **Baseline SHA-256:** `79baa7667142ca61a3d128ee250dc16c3d61f9c3d37d82d33b0d1be20a05d2f8`
- **Harness fixes commit:** `5c703926d5c6d31cfe9e698fcc53691afd61f810`
- **Artifact root:** `/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate/`
- **Synthetic-only:** all fixtures are disposable synthetic histories; no personal/operator history was read. Automated offscreen Linux VTE; not a human study.

## Commands run

```sh
python3 scripts/usability/ux34_validate.py \
  --binary /home/abhishekash/abhi-codes/agentic/agenturm-ux34/candidate-bin/agenturm \
  --expected-sha256 5e9e904423a8de3d30d27797d35729b6d12b75f0558f1f65035d4a3f0d2527c9 \
  --out /home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/candidate \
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
  --expected-sha256 5e9e9044... --out .../ux34/candidate \
  --label candidate --fixture ten-agent-review --size 120x36 --overwrite \
  --compare-to .../ux34/baseline/measure.json
```

## Coverage

- **11 scenarios:** 8 required workflows (`branch-cleanup-followup`, `completed-implementation`,
  `failed-verification`, `code-review-no-edits`, `research-no-checks`, `active-updating`,
  `delegated-worker-failure`, `long-reply-conclusion`) plus `ten-agent-review`,
  `permission-denied`, `revoked`.
- **4 sizes for every scenario:** 160x45, 120x36, 80x24, 60x18.
- **188 frames** captured (Agents, Agents-selected, full-screen Review, Activity, plus worker Review and permission modal), **0 errors**, **0 missing required frames**, all PNG/TXT hashes verified.
- **Wide split / compact Review:** at 160x45 and 120x36 the Agents screen is a persistent wide split with the Review pane beside the roster; at 80x24 and 60x18 Agents is compact and `Enter` opens full-screen Review. Full-screen Review is captured at all four sizes. Activity was captured for every scenario at every size (44 Activity frames).
- **297 key tests** executed at 80x24 across all scenarios (27 per scenario: Agents + Review sequences + quit), plus dedicated `ux34_keys.py`, `ux34_input.py`, and interactive checks.

## Pass/fail matrix

| Scenario | Agents/Review readable | Key/next action | Special validation | Result |
| --- | --- | --- | --- | --- |
| branch-cleanup-followup | REQUEST, FOLLOW-UP, AGENT REPORTED, OBSERVED WORK all present; 60x18 body needs scroll | `Next r Read agent reply`; `s Activity` | 1-action return, Activity all sizes | PASS |
| completed-implementation | Request, Agent reported, OBSERVED WORK Changes/Checks/Activity | `Next r Read agent reply` | 1-action return, Activity all sizes | PASS |
| failed-verification | Failed status, Agent reported, OBSERVED WORK Tests failed, NEEDS ATTENTION bullets | `Next Enter Open Activity · check` | Failed evidence 1 action at 160/120/80; Activity 2nd action at 60x18; 1-action return | PASS |
| code-review-no-edits | Request, Agent reported, OBSERVED WORK read succeeded; no edit/check row | `r Read agent reply` | 1-action return, Activity all sizes | PASS |
| research-no-checks | Request, exact answer, OBSERVED WORK read succeeded | `r Read agent reply` | 1-action return, Activity all sizes | PASS |
| active-updating | Agents WORKING / pytest started; Review running, Latest reply, OBSERVED WORK pytest started | `Next s Open Activity` | 1-action return, Activity all sizes | PASS (static snapshot) |
| delegated-worker-failure | Worker Review shows failed request/report/OBSERVED WORK/NEEDS ATTENTION; same-source ten-agent row nests `Delegated retry review › Worker retry failure Failed` | `Next s Inspect the failed turn's evidence` / worker `Enter Open Activity · check` | Worker Review all sizes; cross-source note below | PASS with cross-source observation |
| long-reply-conclusion | 9,994-byte reply; reader top shows excerpt/limit notice; reader bottom shows `Conclusion: Do not deploy this release.` | `r Read agent reply`; PgDn scroll | Conclusion visible after scroll at all sizes (3/3/8/14 scroll changes); scroll anchor preserved on resize | PASS |
| ten-agent-review | Header `3 need attention · 1 working · 6 completed`; filter counts `All 10 | Needs attention 3 | Working 1 | Completed 6`; 10 shown; rows match fixture | Enter selects target; rapid Down/Up changes selection | Selection/filter preserved across 80/60/120 resize; 60x18 scroll reaches remaining rows | PASS |
| permission-denied | Review shows `Next Agent reply hidden · a Enable replies`; reply body/canary hidden | `a` opens `Agent reply access` modal with Source/Kind/Status/Permits/Revoke/Grant; Esc closes | Modal open/close all sizes; canary false; 1-action return | PASS |
| revoked | Same concise hidden state; no reply body/canary | `a` modal; Esc closes | Modal all sizes; canary false; 1-action return | PASS |

## Rendered evidence inspected

Representative text frames were read at 160x45, 120x36, 80x24 and 60x18; PNGs were verified present/nonblank with dimensions/hashes in `manifest.json` (e.g. 1442x812 for 160x45, 722x434 for 80x24, 542x326 for 60x18).

- **Branch cleanup follow-up:** Review shows `REQUEST / Clean up all merged local branches...`, `FOLLOW-UP / Which remote branch did you keep, and why?`, `AGENT REPORTED / Kept release/2.4...`, `OBSERVED WORK / Activity read succeeded`; at 60x18 Down scroll reveals the report body.
- **Completed implementation:** `OBSERVED WORK` shows `Changes edit completed · change not confirmed`, `Checks pytest passed`, `Activity Tests passed`.
- **Failed verification:** Agents row `› Failed retry review ... Failed / cargo test failed · Turn failed`; Review shows `NEEDS ATTENTION • Turn failed • cargo test failed`, `Next Enter Open Activity · check`; 60x18 Activity shows selected `cargo test Failed`.
- **Code review/research:** Request, agent answer, and `OBSERVED WORK Activity read succeeded` with no fabricated edits/checks.
- **Active updating:** Agents `WORKING / Active retry migration / pytest started`; Review `running`, `AGENT REPORTED Latest reply`, `OBSERVED WORK Activity pytest started`, `Next s Open Activity`.
- **Delegated worker:** same-source ten-agent Agents shows `Delegated retry review › Worker retry failure Failed` under NEEDS ATTENTION and parent `Delegated retry review Completed`; worker Review shows failed pytest evidence.
- **Long reply:** reader top shows `[Truncated excerpt: showing verified beginning and ending; the middle is omitted. 9.8 KiB full reply; preview limit 8 KiB, source limit 16 KiB...]`; scrolling reaches `Section 47/48` and `Conclusion: Do not deploy this release.` at every size.
- **Permission/revoked:** `Next Agent reply hidden · a Enable replies`; modal shows exact source, kind, status `Not shared · explicit approval required`, permits/revoke/grant; press `a` while hidden; no reply text/canary.
- **Ten-agent:** counts exactly match the fixture; 160x45/120x36 show all 10 rows, 80x24 shows 9 initially (10 shown), 60x18 shows 6 initially; Down scrolls to remaining completed rows. Focused selection shows `Checkout verification failure` with `cargo test failed · Turn failed` and nested worker failure.

## Keyboard validation

- **`ux34_validate.py` key suite:** 297 key tests, 0 errors. Enter opens Review all 11; Esc returns Agents preserving selection all 11; Tab opens Prompts; `/` opens Search; Space marks reviewed; r opens reply reader / permission explanation; c Changes; s Activity; a permission modal; `?` Help; `Ctrl+P` palette; q quits all 11. Up/Down works on multi-row and scroll; no-ops are single-row selection or content-fits cases (recorded in manifest).
- **Special checks:** rapid navigation changed selection (`Branch cleanup follow-up` -> `Retry configuration research`); search typing isolation kept literal `r s a q c ?` in the search field with no shortcuts/help/palette/reply/modal; first Esc left search-filter state and second Esc restored Agents; resize selection/filter preserved at 80x24, 60x18, 120x36; reply reader scroll anchor `Section 39` preserved across 120x36 -> 80x24 and conclusion remained reachable after resize; immediate Down during startup stayed usable and selected `Branch cleanup follow-up`.
- **`ux34_keys.py`:** exit 0 — `OK agents` (Up/Down, r route, search literal `q?rcsa `, Space review saved, c Changes/Esc, contextual help `/themes`, Ctrl+P `q?`, q quit), `OK overview-access-activity` (contextual help, r reader keys, granted modal q ownership, s Activity `/q?rcsa `, unauthorized concise hidden + r explanation + a modal Tab/Enter cancel + Enter approve + q quit), `OK review` (Ctrl+R, help search controls, s Activity, Esc, c Changes, q quit).
- **`ux34_input.py`:** exit 0 — roster search typing `gq4?:m`, resize `80x24->120x36->60x18->80x24` preserving query/selection, Activity search `gq4?pytest`, F1 help layering, Enter detail/Esc layering, back to roster, q.
- Outputs saved under `candidate/key-scripts/ux34_keys.{out,err}` and `ux34_input.{out,err}`.

## Responsiveness / idle work (ten-agent-review, 120x36)

| Metric | Baseline `79baa766…` | Candidate `5e9e9044…` |
| --- | --- | --- |
| Cold Enter-to-visible-frame | 10.125 ms | 9.991 ms |
| Warm samples (3) | 9.825, 14.006, 15.093 ms | 13.883, 10.555, 14.440 ms |
| Warm range / median | 9.825–15.093 / 14.006 ms | 10.555–14.440 / 13.883 ms |
| Idle CPU % samples (3 x 1 s) | 0.986, 0.0, 0.0 (mean 0.329) | 3.946, 0.989, 0.0 (mean 1.645) |
| Idle RSS KiB min/median/max | 54,600 / 54,600 / 54,600 | 48,088 / 48,092 / 48,092 |

Method: automated offscreen Linux VTE; `perf_counter` around PTY Enter feed until first rendered text change; 1 cold sample after Agents ready + 3 warm repeats in same process after Esc restore; 4 ms poll; idle /proc CPU/RSS over three 1-second windows on one process. **Limits:** tiny sample only; no p95 or human-timing claim; host load/profile/fixture affect values; candidate first idle window contains a one-window CPU spike (3.946%), so 3 s is insufficient to claim an idle-CPU regression. Key-to-visible ranges overlap; candidate RSS is ~6.5 MiB lower in this sample. JSON/MD/HTML: `baseline/measure.*` and `candidate/measure.*`.

## Product observations / issues for orchestrator

1. **Cross-source delegated worker attribution (non-blocking gap):** in same-source ten-agent fixture candidate nests `Delegated retry review › Worker retry failure Failed`; in the dedicated two-source `delegated-worker-failure` fixture Agents shows separate `Worker retry failure Failed` and `Delegated failure review Completed` rows, and the parent Review shows no worker-failure line. If cross-source parent/worker attribution is required, this is a gap; same-source attribution works.
2. **Long reply preview limit remains visible (documented limitation):** 9.8 KiB reply reader says `Truncated excerpt: showing verified beginning and ending; the middle is omitted. 9.8 KiB full reply; preview limit 8 KiB, source limit 16 KiB. Open Work log for the recorded source record.` The required final conclusion `Do not deploy this release.` is reachable by real scrolling at all sizes; middle sections are omitted from the reader preview.
3. **Compact 60x18 vertical clipping (minor):** branch-cleanup Review initially shows only the `AGENT REPORTED` heading with the reply body below the fold; Down scroll reveals it. Failed-verification exact `cargo test Failed` needs the Activity action (second action) or scroll at 60x18; ten-agent shows 6 of 10 rows initially with `10 shown` and no explicit scroll hint on Agents footer (Down scroll works). Footer hints `↑↓ scroll` / `s Activity` are present where applicable.
4. **Search Esc layering (observed behavior, matches input contract):** first Esc leaves the literal query as a search filter (`first_escape_screen_kind=search`); second Esc clears it and restores Agents. `ux34_input.py` validates this layering.
5. **No product code changes were made.** Harness fixes committed on `ux34/validation`: candidate new Review vs classic Overview classification, candidate search overlay detection, wide-split Agents metadata, corrected search/resize check assertions, and `ux34_keys.py` acceptance of the concise hidden-reply wording (`Agent reply hidden · a Enable replies`) and candidate permission explanation while still asserting body non-disclosure.
