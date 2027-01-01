# UX33 final-delta addendum (Role H, after PASS on 1131cbf)

**Acceptance stands: PASS. No rejection remains for final handback.**

- Final code SHA inspected: `4f586e749fa2084984540450c4ca65728e35c31e`
  (style-only after `8c66fac4`; docs commits `3a4ec00b`/`a0e99b1d` are
  report-only).
- Final rebuilt binary independently verified by H:
  `/home/abhishekash/abhi-codes/agentic/agenturm-ux33/wt-integration/target/debug/agenturm`
  (copied read-only) `agenturm 0.3.34`, SHA-256
  `9e24edebf7df379450daffebdc752fd01abc9cf428e3b2ef4bc7f4acadc240fe`.
- H full final-binary rerun (80x24 + 120x36, all 14 scenarios):
  `review/candidate-final-binary/candidate-manifest.json`
  (SHA-256 `c7b08581d2f28c35fbbfedae447ae03b6f290e2d29fad85550fc415063858de7`),
  280 frames, **0 rejections, 0 gaps**, all 24 title-hidden checks pass.
- H final-binary 60x18 recheck for pending-third/latest-reply:
  `review/candidate-final-binary-60/candidate-manifest.json`
  (SHA-256 `f29436a36ce2c5539ce87537738df962af361fac25e6c7b35cbd85967af5e474`),
  14 frames, **0 rejections, 0 gaps**.
- O final-delta manifest inspected:
  `review/candidate-head/candidate-manifest.json`
  (SHA-256 `51310e2ff4357fcb09361344649b4fd747c1702c4014d80df1284448a742467d`),
  binary SHA `68084a…` (pre-style), pending-third/latest-reply at
  80x24/120x36/60x18, 0 rejections/gaps, title-hidden 6/6 pass. H diffed the
  pending-third and latest-reply frame texts (all three sizes) against the
  final binary `9e24edeb…`: **identical** after normalizing relative age text.
- Final timing file `review/candidate-final-timings.json` (SHA-256
  `d300073f7ce13e736795501ed02efe422c7323699720af9528d3b5611d32727c`) now
  records final binary `9e24edeb…`: 80x24 Overview cold 97.733 ms / warm median
  108.597 (104.369–122.606), reply cold 34.776 / warm median 36.044
  (35.731–37.069); 120x36 Overview cold 117.647 / warm median 117.258
  (113.361–118.764), reply cold 43.142 / warm median 39.180 (36.660–39.899).

## Drift observations removed

1. pending-third at 80x24/120x36/60x18 no longer shows stale
   `Reported outcome Completed`; it shows `Current work Running`, `You asked
   Third: is the settlement ledger updated?`, `Agent reply Waiting for a reply
   · this question is not paired with an earlier answer`, `Duration 50s so
   far`, `Request Recorded`, `Action Enter · Open exact evidence`. No old reply
   paired. `Request Recorded`/`Action` on a waiting turn remain a minor
   wording observation, not a rejection.
2. latest-reply at 80x24/120x36/60x18 now shows `Last action read succeeded`
   (instead of generic `File operation succeeded`), `Latest reply` label, no
   `Final answer/reply`. Fixed.
3. `ad0b6d9a` cherry-picked H's hardened acceptance/timing scripts; integration
   scripts match H branch copies (`ux33_review.py` SHA `0f57a153…`,
   `ux33_timing_vte.py` SHA `81161878…`).

## Residual limitations/uncertainties O should state in the report

- **Binary provenance nuance:** paired frames in `review/candidate-final/`
  were captured on binary `1131cbf…` (`bfd175e1` era); final-delta recheck
  frames (`review/candidate-head/`) were captured on `68084a…` (pre-style);
  final code is `4f586e74` and final rebuilt binary is `9e24edeb…`, which H
  independently reran full 14 scenarios (280 frames) and pending/latest 60x18
  with 0/0. Report should list the final binary SHA-256 `9e24edeb…` (or refresh
  candidate-head manifest with final binary) and say frame texts are identical.
- 80x24 footer clips `P prompts`/`s work log`/`Ctrl+R`/`u usage` when both
  Enter and `r` hints are shown; 60x18 also clips the `r read agent reply` hint
  (all keys still work and appear at 120x36).
- 60x18 failure detail clips Invocation/revision below the fold and
  `↑↓ scroll` keys did not move that detail screen in H's probe; exact failure
  identity verified at 80x24 and 120x36.
- Synthetic fixture tool/check observations share one timestamp with
  hash-derived event IDs, so implementation `Last action edit` vs
  `Checks pytest passed` row choice is anchor-sensitive; edit+pytest remain in
  Work log/exact evidence.
- Delegation parent Overview observed work is duration/outcome only (no parent
  tool operation; relation retained on child source); worker Overview shows
  `Checks pytest passed` but not the edit row (available via exact evidence).
- Overview excerpts flatten paragraphs/fenced code and hard-wrap mid-token at
  narrow width; full reply reader preserves paragraphs/code/Unicode and wraps
  at word boundaries.
- Unsupported Pi fallback shows request/read/outcome/duration and no fabricated
  reply, but no explicit `Agent reply unavailable` row.
- Timings are debug-profile automated VTE proxies (one cold + five warm,
  median/min/max), not human measurements; no baseline timing comparison is
  claimed; title-hidden is element inspection plus H reading, not a human
  stopwatch. Synthetic-only fixtures; real model-produced OpenCode runtime
  reply remains unverified (already stated in O report).
