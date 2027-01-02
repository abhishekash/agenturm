# UX34 baseline findings — previous CI-qualified candidate

- **Binary:** `/home/abhishekash/abhi-codes/agentic/agenturm-ux33/repair739/candidate-bin/agenturm`
- **SHA-256:** `79baa7667142ca61a3d128ee250dc16c3d61f9c3d37d82d33b0d1be20a05d2f8`
- **Captured:** automated offscreen Linux VTE, 2027-01-02 UTC
- **Fixtures:** disposable synthetic histories only; no personal/operator histories read
- **Artifacts:** `/home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/baseline/`
  (`manifest.json`, `findings.json`, `findings.md`, `findings.html`, 120 frames, 470 key tests, 9 fixture-metadata files)
- **Command:** `python3 scripts/usability/ux34_baseline.py --out /home/abhishekash/abhi-codes/agentic/agenturm-decision-plan/ux34/baseline --overwrite`

## Verification

Agents, opened Overview and opened Review frames exist for **all 9 workflows × all 4 sizes**
(160x45, 120x36, 80x24, 60x18): 120 frames, 0 missing. The binary SHA-256 matched before capture.

## Workflows captured

`review-no-checks`, `implementation`, `failed-verification`, `research-no-checks`,
`live-updating` (static active/no-completion-boundary snapshot), `delegated-worker-failure`,
`long-reply-conclusion`, `permission-denied` (no assistant grant), and
`generic-operation-labels` (named file/shell work).

## Baseline usability failures captured

1. **Generic operation labels instead of named work.** Review/no-check, research and
   generic-operation workflows show `Last action read succeeded` or `edit succeeded`,
   `Action Enter · Open Work log · operation`, and Review rows `Tool file · succeeded` /
   `Tool shell · succeeded`, hiding the known file path and test command.
2. **Delegated worker failure is not surfaced on the parent.** The roster shows the parent
   `Delegated failure review` as `◇ Ready` and the failed worker as a separate `× Failed` row;
   the parent Overview has no worker-failure attention item or link to the failed child.
3. **Live/updating state lacks concrete current work.** Active fixture renders `● Working`,
   `Current work Running · no current operation recorded`, `Last action read succeeded` and
   a generic request/work-log action while showing `Duration 1m 15s so far`.
4. **Long reply is shown as a technical byte-bound excerpt.** Overview replaces the report
   with `[Truncated excerpt: first 7.8 KiB of 9.6 KiB; preview limit 8 KiB, source limit
   16 KiB. Open Work log for the recorded source record.]`; full reply requires `r`.
5. **Permission-denied state requires vault-style access jargon.** Overview shows
   `Latest reply Permission required · Agent reply needs separate content approval for this
   source`, `Reply access Not shared ... a inspect and approve`; reply body stays hidden and
   `r` is not advertised.
6. **Failed verification uses generic outcome wording.** `Failed operation cargo test failed`,
   `Reported outcome Failed`, and `Action Enter · Open Work log · failed operation` are shown;
   the failure is reachable but not described as a verification outcome.
7. **Small screens clip content vertically.** At 60x18, Overview omits `Duration`/`Action`
   rows for several workflows and truncates long-reply text earlier; footer hints wrap.
8. **Key destinations mostly work; no dead advertised destination found.** `Up/Down`
   selection works with multiple rows; `Enter`, `Esc`, `Tab`, `/`, `r`, `c`, `s`, `a`, `?`,
   `Ctrl+P`, `F2`, `P`, `N`, `I`, `u`, `t`, `Ctrl+R` open visible destinations; `q` quits.
   Advertised `1 Agents` has no visible change because Agents is already the current view.
   `r` on permission-denied is not advertised and produces no visible change (expected).

## Limitations

Automated offscreen VTE captures, not a human study; static synthetic live-style fixture, not
a running collector; key tests cover 80x24 for every workflow plus all four sizes for
`review-no-checks`; baseline candidate only, no product edits.
