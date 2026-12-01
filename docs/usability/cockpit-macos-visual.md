# Agenturm on Apple Silicon: the terminal frames

[Open the native before/after gallery](cockpit-macos-visual.html). If you are casting a design vote, [start with the unlabeled ballot](cockpit-review/index.html) instead.

**Passed:** the release cockpit ran in the native [SwiftTerm 1.20.0 AppKit terminal view](https://github.com/migueldeicaza/SwiftTerm/blob/5d14406844143538cd8f8851d2d8a67c1fe443e5/Sources/SwiftTerm/Mac/MacLocalTerminalView.swift) on **macOS 15.8.2 arm64**, with Menlo 12. The [GitHub Actions run](https://github.com/abhishekash/agenturm/actions/runs/46720847832) captured **16 terminal surfaces in eight before/after pairs**. This compares the reference `36206cca` with the exact implementation merge `92efbec8` from [#469](https://github.com/abhishekash/agenturm/pull/469), not an arbitrary later release.

## What was observed

| Appearance | Terminal grid | Captured states | Selected task row, before → after |
| --- | --- | --- | --- |
| Observation | 80×24 | Roster, palette | 9 → 8 |
| Observation | 60×18 | Roster | 9 → 8 |
| Observation | 120×24 | Roster | 9 → 8 |
| Bright | 80×24 | Roster, palette | 9 → 8 |
| NO_COLOR | 80×24 | Roster, palette | 9 → 8 |

The same temporary archive and selected task were used in both arms. The AppKit view started the real executable on its own PTY, sent the palette and Escape keys, checked the restored task, and quit it. Cell checks distinguished the destination underline from the bracketed filter, preserved the CJK title and observed state, checked the saved Bright and Observation backgrounds, and found reverse selection without an RGB background under `NO_COLOR`. The 120-column roster had a preview. The check sampled the vertical ink itself: the preview seam and each candidate palette’s right edge had to fall inside the column occupied by the corresponding rule, across more than three quarters of its sampled height. Each pair had identical pixel dimensions and different raster contents.

**Where the pixels came from:** SwiftTerm’s own `TerminalView.draw` rendered its live screen into an AppKit bitmap with Core Text. These are not Rust TestBackend cells, a Python ANSI reconstruction or a screenshot of the runner’s desktop. The archived PNGs were decoded and converted losslessly, including alpha, for the offline gallery. Transparent cells are displayed against the same black background configured for the terminal view. The [receipt](cockpit-macos-receipt.json) lists their original SHA-256 digests and dimensions.

**Why test the ink?** An [earlier run on SwiftTerm 1.10.1](https://github.com/abhishekash/agenturm/actions/runs/46719859149) passed the cell checks but painted the wide candidate seam at x=556, left of its logical column (roughly x=570–577). The Bright palette’s right edge was also displaced in *both* revisions. We kept both Agenturm binaries and Menlo 12 fixed, switched the test emulator to [1.20.0’s pixel-snapped cell geometry](https://github.com/migueldeicaza/SwiftTerm/blob/5d14406844143538cd8f8851d2d8a67c1fe443e5/Sources/SwiftTerm/Apple/AppleTerminalView.swift), and added the raster assertion. This qualifies the named newer emulator, not the older one.

**Limits:** this tests the native SwiftTerm view, not Apple Terminal.app, iTerm2, display composition latency or a physical monitor. An [earlier WezTerm GUI attempt](https://github.com/abhishekash/agenturm/actions/runs/46520293945) could not allocate an OpenGL pixel format on this hosted Mac; that is not a WezTerm pass or a finding about physical Macs. The separate [independent design review](https://github.com/abhishekash/agenturm/issues/473) requires an actual reviewer preference and a maintainer disposition. CI does not supply either.

## Reproduce

From the repository on an Apple Silicon Mac, point `BASELINE` at the previous binary and `CANDIDATE_BIN_DIR` at the candidate binary and its matching source adapters. The [workflow](../../.github/workflows/cockpit-macos-visual.yml) identifies the exact archives and digests, verifies their source commits, and builds from the two pinned revisions in separate target directories if the artifacts have expired.

```sh
work=$(mktemp -d)
swift build --package-path scripts/usability/macos_emulator --scratch-path "$work/view" -c release
python3 scripts/usability/macos_terminal.py "$BASELINE" "$CANDIDATE_BIN_DIR" \
  --native-view "$work/view/release/MacCockpitCapture" --output "$work/frames"

# To inspect the original PNGs and screen text while the Actions artifact is retained:
gh run download 46720847832 -R abhishekash/agenturm -n macos-cockpit-frames -D "$work/download"
```

This procedure creates only a synthetic archive. It requires neither an existing agent session nor screen-recording permission. [Linux VTE and tmux results](../cockpit-visual-system.html) cover the other tested environments.
