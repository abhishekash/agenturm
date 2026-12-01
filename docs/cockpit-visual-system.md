# Agenturm cockpit: the visual system in use

[Open the illustrated component sheet and before/after gallery](cockpit-visual-system.html). These are frames from the running Rust cockpit, not the [original design sketches](cockpit-visual-system-plan.html). The reference build is `36206cca`; its UI source is unchanged from the plan’s `916ca045` baseline.

## Read the screen

On Agents, the **underline says where you are**, **brackets say what is filtered**, and the **full row with › says what Enter will open**. The little mark beside Last state belongs to the observation, not the selection. For example, `◇ Ready` is a recorded lifecycle badge, not a passed check. A state for which request coverage is incomplete keeps its last-reported treatment; no state summary is a dash. Nothing here approves a request, steers an agent, or upgrades a tool result to a verified outcome.

The first task on the pinned 80×24 fixture is on row **8**, formerly row 9. Removing the blank header margin adds room for evidence without removing a control. Ages line up on the right. Selected tasks retain a bold subject and a quieter identity line: an early pass made both bold and was revised after comparing the frames. At 120×24 the Agents preview has a single shared edge. Home stays single-pane there and splits at 120×32.

## Component sheet for contributors

Paths below are relative to `crates/applications/agenturm-ui/src/`. `components.rs` owns paint and geometry, `theme.rs` owns palette and cell widths, `keymap.rs` owns bindings, and `workspace/navigation.rs` owns pointer targets. Do not give a drawing helper a provider ID, a database handle or a new action.

| Element | Use | Avoid |
| --- | --- | --- |
| Embedded pane / overlay | `pane` for an inset and title rule; `columns` or `seam` for one divider. `dialog` closes a floating contour and adds a side gutter when it fits. Behind a chooser, the underlying keys and row lose their focus styling. | Nesting full rectangles, moving the wrap budget without the scroll calculation, or leaving a modal’s background clickable. |
| Task / row | Bold subject, ordinary observed value, muted supporting line. `rich_selection` fills the two-line footprint without bolding the identity. Dense evidence tables keep single rows and subtle striping. | Giving the selection a success color or using the disclosure triangle as the selection cursor. |
| Destination / scope | `tab` underlines the active label in place; a dumb terminal also gets an ASCII marker. Brackets mark an active scope or state filter. | Treating a tab, a filter and a focused row as the same filled button. |
| Keys / fields | Pass key and verb separately to `hints`. Use its reported rectangles for hit testing. `legend` adapts existing control-only strings; never pass an observation or user query as a control legend. `field` measures graphemes and reserves the caret before the tail of the value. | Truncating a verb mid-word, registering the gap as clickable, or sending private text to a renderer when a redaction is required. |
| Reader / receipt | Keep original content outside the decorative layer. Evidence labels are muted; wrapped values continue at their own indent. Long labels move above the value. A prompt index keeps a quiet context marker when focus is in the reader. | Reformatting the source body as UI chrome; styling an earlier permission decision as current authority. |
| Chart / notice | One emphasized bar series, quiet dates and coverage marks, right-aligned values. A reported zero has a printed zero; absence stays “Unreported.” Error text and destructive titles can use the error role without painting the whole panel red. | Filling missing measurements, adding an idle animation, or giving a danger action the same meaning as keyboard focus. |

## Coverage and limits

| Surface family in the [panel ledger](usability/panel-ledger.html) | Renderer / implementation status | Evidence |
| --- | --- | --- |
| Agents, Today/History/search, Home, task detail, selected request | `workspace/command_center*`, `workspace.rs`, `workspace/navigation.rs` — migrated | Mixed providers, folded groups, inline search, empty/loading/unavailable, wide boundary, keyboard and pointer. |
| Commands, session chooser, appearance, help | `palette.rs`, `theme.rs`, `help.rs` — migrated | Unfocused → open → edited → no matches → closed. Resize through 80→120→60→80; exact painted glyphs and styles restored, including wide glyphs. Disabled items and private-reference masking retain their existing behavior. |
| Activity, inspector sections, permission history/events, MCP, Tools, Operations, Traces, Findings and evaluation receipts | `workspace/inspector.rs`, `evidence_view.rs`, `operation_table.rs`, `findings.rs`, generic pane renderer — migrated | Archive replay checks the active underline as well as section contents. Pinned row, owner, page scope and redaction tests retained. `permission_timeline.rs` supplies data, not paint. |
| Prompt index/chooser, source readers, exact-turn/session review, review notes and exports | `workspace/prompt.rs`, `workspace/view_io.rs`, `workbench.rs` and shared panes — migrated chrome | Original/previous/latest reads, unavailable readable mode, scroll, revoke and return. Captured synthetic reader text only by explicit selection. Protected payload transport itself has no visual treatment. |
| Host now/history, Metrics, Usage chart/list, evaluations and investigation | `workbench*`, `metric_history.rs`, `usage_chart.rs` — migrated | Units and coverage, zero vs missing, empty host archive, retained failure signals. No inspection of the operator’s live processes. |
| Saved tasks and versions, links, decisions, handoffs, workflow/inbox/incidents/settings | `workbench*` — migrated via pane, field, list and footer components | Populated tasks, empty handoffs, editing/resizing a draft, cancellation, and the actual delete-confirmation state. No delete or OS clipboard write for the screenshots. |
| Receiver/remote metadata, pending, findings, disconnected and partial states | `live_receiver*` — migrated tabs, pane and legends; guarded output path unchanged | Offline fixture and guarded-reader tests. No external receiver, SSH host, delivery service or live agent was operated for visual qualification. |

The Linux PTY sweep visited **62 states at each of 60×18, 80×24 and 120×36**, plus **10 empty routes per size**. The independent configured `fixture.reader` replay passed, as did the full, degraded and standalone-provider PTY stories. The pre-existing ordinary-view audit flagged 46 samples before and 46 after; it checks identifiers and wording, not polish. This work does not claim those content issues are fixed.

**Visual review.** The implementing agent preferred the new 80×24 frame in a label-shuffled side-by-side: the selected task was easier to pick out without a box above and below it, and the tab no longer looked like a second selection. This is not independent design sign-off. Linux x86-64 was exercised directly in VTE 0.76 (DejaVu Sans Mono 11, 9×18-pixel cells) and inside an isolated tmux 3.4 session; `NO_COLOR` ran separately. All five saved palettes were rendered. Essential text roles were tested against their supplied backgrounds at ≥4.5:1. A [follow-up native macOS terminal check](usability/cockpit-macos-visual.html) passed on Apple Silicon with SwiftTerm 1.20.0: eight before/after pairs, with the preview and dialog rules checked in actual pixels. The [blind review ballot](usability/cockpit-review/index.html) is with the [independent reviewer](https://github.com/abhishekash/agenturm/issues/473); a CI pass is not a human signature.

## Measurements

Warmed release binaries, same synthetic archive, two alternating arms, **32 samples per action per arm** after warmup. Values are milliseconds to the PTY read that produced the expected screen change (pyte 0.8.2), not compositor or monitor latency. Both resizes keep 24 rows. Neither paused archive emitted any bytes during its one-second settled observation. No repaint timer was added.

| Action | Baseline p50 / p95 | New p50 / p95 |
| --- | ---: | ---: |
| Select next | 1.015 / 1.346 | 1.085 / 1.520 |
| Select previous | 1.631 / 2.263 | 1.553 / 2.294 |
| Open palette | 2.774 / 3.806 | 2.748 / 3.872 |
| Close palette | 1.654 / 1.987 | 1.535 / 1.927 |
| Resize 80→120 | 3.760 / 5.337 | 3.289 / 4.649 |
| Resize 120→80 | 1.436 / 1.963 | 1.557 / 1.905 |

All six candidate p95 values were below the [16 ms prepared-navigation target](cockpit-performance-plan.html). The table is the run after the test suite settled. A second 32-sample run overlapping the workspace checks had a worst candidate p95 of 8.933 ms (wide resize). Neither run establishes a speedup or measures a live provider read. At 80×24, **840/1,920** fixture cells changed symbol; **1,071** changed styling (807 in monochrome). At 60×18 the corresponding counts are 467 and 565; at 120×24, 988 and 1,242. Symbol and style changes can overlap. Repeating the pinned candidate capture produced identical cell files across all five sizes.

## Reproduce

Use independent release binaries from the two revisions; build adapters with `cargo build --workspace --locked`. From the candidate checkout:

```sh
frames=$(mktemp -d)
AGENTURM_UI_CAPTURE_DIR="$frames" cargo test --locked -p agenturm-ui --lib
NO_COLOR=1 AGENTURM_UI_CAPTURE_DIR="$frames" cargo test --locked -p agenturm-ui --lib
# For a saved theme: supply an isolated XDG_CONFIG_HOME/agenturm-rust/ui.json
# containing {"theme":"Bright"}, and set AGENTURM_UI_CAPTURE_THEME=Bright
# when running command_center_pinned_frames_keep_tasks_and_controls_readable.

# pyte==0.8.2 in an isolated Python environment for PTY replay and timing:
python scripts/usability/audit.py --bin-dir target/debug --check-fixed
python scripts/usability/visual_bench.py "$BASELINE" "$CANDIDATE" --bin-dir target/debug

# Optional Linux GTK3/VTE capture. Pass a new empty output directory.
GDK_BACKEND=x11 /usr/bin/python3 scripts/usability/terminal_pairs.py \
  "$BASELINE" "$CANDIDATE" --bin-dir target/debug --output "$frames/vte"
```

The gallery embeds the images; it requires neither network access nor a running cockpit. To revert the visual treatment, revert the UI change. No schema, dependency, preference, binding, provider contract or stored history migration is involved.
