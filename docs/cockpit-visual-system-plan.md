# Agenturm: a visual system for the terminal cockpit

**Implementation plan · baseline `916ca045` · original proposal.** [Implemented component sheet, paired captures and results](cockpit-visual-system.html). [Open the illustrated plan](cockpit-visual-system-plan.html). The aim is to give every Agenturm surface the finish of Agent of Empires without making Agenturm look like a copy. Keep Rust, Ratatui, Crossterm, existing actions and the five saved themes. Change the drawing, not the job the product does.

## 1. The visual decision

**Build around the task row, not the box around it.** The task title should be the strongest text in the frame. A quiet olive canvas, one shared seam between panes, a stable status gutter and light key legends should make the rest feel like one instrument. Keep the best detail already in Home: a strong first line, quieter identity beneath it and age aligned at the right. Use its two-line rhythm for rich items, not for every row in a dense table.

Borrow three specific details from AoE: [adjacent panes share an edge](https://github.com/agent-of-empires/agent-of-empires/blob/689436e23dfd5b985679f6cdede5ffd901e1bd90/src/tui/home/render.rs); [keys and verbs are drawn as separate spans](https://github.com/agent-of-empires/agent-of-empires/blob/689436e23dfd5b985679f6cdede5ffd901e1bd90/src/tui/components/hint_buttons.rs); [status marks occupy a small, predictable gutter](https://github.com/agent-of-empires/agent-of-empires/blob/689436e23dfd5b985679f6cdede5ffd901e1bd90/src/tui/home/icons.rs). Do not copy its logo, amber palette, embedded agent artwork or session controls. No gradients, shadow panels, icon font, full-screen pulse, or invented activity to fill blank space.

### The first paired frame

The **before** is the first ten rows of a real Observation-theme 80×24 `TestBackend` capture, with trailing blanks removed. Both excerpts show the same synthetic tasks, counts, states and selection. The **proposal** is a drawing target, not a candidate capture. The HTML shows the cell styling as well as the characters.

```text
  Agenturm command center  ·  v0.3.18                         F2 Themes  ? Help
  Views  [1 Agents]  2 Activity  3 MCP  4 Traces  5 Host  6 Metrics  7 Findings
  T Today 14  [O History 14]  G Group: Project
  State [All 14]  Attention 1  Working 2  Ready 8  Inactive 1  E Errors 1
 ╭ Tasks ─────────────────────────────────────────────────────────────────────╮
 │   Task                                       Agent      Last state Updated↓│
 │                                                                            │
 │   team/agenturm · 10                                                       │
 │› ▸ Implement agent tool hierarchy            Codex      Working    2m ago  │
 │    Repair prompt history                     Codex      Ready      5m ago  │
```

```text
 Agenturm  /  Agents                      v0.3.18             F2 Themes  ? Help
 1 Agents   2 Activity   3 MCP   4 Traces   5 Host   6 Metrics   7 Findings
 T Today 14    [O History 14]    G Group: Project
 [All 14]   Attention 1   Working 2   Ready 8   Inactive 1   E Errors 1
 Tasks ───────────────────────────────────────────────────────────────────────
     Task                                      Agent      Last state    Updated↓
     team/agenturm · 10
 › ▸ Implement agent tool hierarchy            Codex      ● Working       2m ago
     Repair prompt history                     Codex      ◇ Ready         5m ago
```

A title rule replaces the perimeter, a single-line underline identifies the active destination **on its existing text** (no extra row), and only the selected task gets a full-width fill. The tree marker stays distinct from selection. Omitting the header’s blank margin buys a row without changing font size or removing a control. Do not force two-line cells where existing rows fit in one. Do not redefine **Ready** as a successful check.

## 2. Component sheet: what to build

Implement these as theme roles and small drawing functions **inside `agenturm-ui`**. The names below describe proposed parts, not new crates or APIs that plugins must implement.

| Element | Drawing contract | A reviewer should reject |
|---|---|---|
| Shell, pane, separator | One-cell horizontal inset where space permits. Title at the first content column. Adjacent panes share one low-contrast seam. Only a floating surface needs a closed perimeter. | Doubled rules, borders touching letters, a third frame around a two-pane split. |
| Type and spacing | Three levels: bold subject, ordinary value, muted metadata. Align title, row content and detail values to repeatable columns. One cell inside a control; two between key/verb groups. Use a blank row between sections, not between every fact. | All-caps headings plus bold rows plus bright borders competing for the same emphasis. |
| Destination, tab, filter | Active destination/tab: bold underline; active filter: tight brackets, ordinary background. Focus: a leading caret or focused field edge. Keep the names, counts, width-dependent aliases and key assignments. | A filter that looks like a selected row; “active” disappearing without color; an extra row just for an underline. |
| List, tree, table | Full-width fill and `›` only on the focused selection. Preserve context selection with a quieter marker when focus is in detail. Reserve separate cells for tree disclosure and status. Left-align names; align numbers/ages at the right edge. Limit striping to dense tables. | A spinner moving the title column; pointer selection landing one row below the painted marker; striping brighter than selection. |
| State and progress | Candidate marks: `!` needs attention, `×` failed, `●` working, `◇` ready, `—` unknown. Resolve from the **existing display state** and retain its label/qualifier. Keep selection color independent of outcome. Use a static marker by default. | Coloring “last reported” as live; a green check on a task meaning tests passed; animation triggered by an old observation. |
| Key strip and notices | Key in accent, verb in ordinary text; keep each pair whole. Separate informational count/scope from command hints. Drop lowest-priority whole hints on overflow; keep the actual escape/help path in context. | `Enter inspe…`, a colored full-width advertising strip, or a notice that changes footer height every refresh. |
| Search, menus and dialogs | Shared label, field surface, visible caret and placeholder style. Menu highlight matches list selection. Dialogs use one perimeter, one-cell side inset, title, content and one hint row. Distinguish destructive intent from focus. Apply to settings/forms and existing confirmation controls only. | Roster search drawn as border decoration while palette search looks like an unrelated product; bright inactive buttons; background resize exposing stale modal edges. |
| Inspectors, readers, logs | Section label muted, observed value normal, selected subject bold. Align short field labels; wrap long values at the value column. Keep original content separate from UI decoration. Show paused-follow/new-output indicators without restyling the entire log. | Formatting source text as application chrome; ellipses cutting wide glyphs; a task title losing focus styling because new output arrived. |
| Metrics, charts and sparklines | Quiet axes and labels, one series emphasis, explicit units; align legends with the plot. Keep missing samples visually distinct from measured zero. Use a text marker or distinct stroke where hue alone would distinguish series. | A decorative filled area implying coverage that was never recorded; a legend that shifts the plot on selection. |
| Empty, loading, error and partial | Use the same leading column as populated content. One short headline, one quieter explanation, then any existing action. Keep the region’s size stable. Error color belongs to the error, not the entire pane. | A blank bordered box, a busy animation on an idle archive, or empty/unknown styled as success. |

### Two details to match across screens

These are component crops, not new pages. The dot and diamond never stand in for their text labels. The narrow gutter at the seam belongs to the preview, not both panes.

```text
 Tasks                              │ Selected task
 › Checkout review       ! Approval │ Checkout review
   payments-web · Pi                │ payments-web · Pi
   Retry refund test     × Failed   │
                                    │ Last state    Approval requested
 Enter Inspect    / Search    ? Help
```

```text
 ╭─ Commands ─────────────────────────────────────────╮
 │ Search   hist▏                                     │
 │                                                    │
 │ › Session history                                  │
 │   Prompt history                                   │
 │                                                    │
 │ Enter Select    Esc Close                          │
 ╰────────────────────────────────────────────────────╯
```

The palette crop illustrates field, caret, result rows and footer; its labels are illustrative, not a proposed change to the command inventory.

**Theme contract.** Start from Observation’s actual canvas `#151a17`, surface `#1c221e`, text `#edf1e7`, muted `#abb4a5`, accent `#dceb5a` and cursor fill `#2b3429`. Keep the olive/lime identity; do not hard-code those colors into widgets. Map each role through `theme.rs` for Observation, Current, Bright, Dark and Solarized. Check text on its *actual* background (ordinary, selected, field, overlay); target ≥4.5:1 for essential foreground/background pairs in the supplied true-color palettes. This is a token check, not a claim about all terminal fonts. In `NO_COLOR`, use weight, underline, reverse and marks; if underline or a decorative glyph is unavailable, retain a textual active marker or ASCII substitute. No Nerd Font dependency.

**Motion budget.** Ship the static design first. If a later pass adds motion, animate one reserved cell only while an existing foreground operation is actually pending. No new idle repaint timer; no blink for failure, hover or selection. Reduced-motion/static output must communicate the same state. No visual feature in this plan requests new telemetry.

## 3. Geometry and ownership

| Terminal | Required composition |
|---|---|
| 60×18 | Single content pane. Preserve the compact navigation/hint variants, status label and target identity. Drop secondary decoration before a content row. Fit the active field and its caret. Below the existing minimum, retain the resize notice. |
| 80×24 | Design reference. Agents keeps one header row, one destination row and two filter rows. The Tasks region begins on row 5 (one-based). Home retains its separate, lighter header and does **not** acquire the Agents filter or tab bars. |
| 120×24 and 120×32 | Exercise the boundary: roster inspector can appear at 120×24; Home remains single-pane until 120×32. At 120×32 preserve Home’s 65-column list and 55-column remainder including divider. Let the preview own the seam; do not spend two columns on it. |
| 120×36 and 160×40 | Keep one list/detail composition. Extra width buys title, detail and chart space, not more nested panels. Test long titles, Unicode, folded trees, dense results and nearly empty lists. |

**Where the drawing lives.** Under `crates/applications/agenturm-ui/src/`, keep `theme.rs` as palette and cell-width owner. Put only used, shared draw/layout parts in a private `components/` module. First candidates: `key_strip`, `pane_frame`, `row`, `field`; add others on a second real use. `keymap.rs` stays authoritative for bindings; `workspace/navigation.rs` owns pointer targets. A draw helper should accept its available `Rect`, style roles and existing labels/actions, and return the exact visible hit rectangles. No second width calculation in input handling. Render only the visible window. Do not introduce a generic widget tree, a new renderer dependency or a second catalog of state names.

**Boundaries.** No changes to provider parsing, approved actions, filter definitions, evidence attribution, persistence, query frequency, or plugin contracts. Labels must not gain facts just to complete a design. Use a configured synthetic adapter with an unfamiliar provider name in the final replay. A renderer that needs to know it is drawing Claude rather than Pi has crossed the wrong boundary.

## 4. Delivery sequence

Effort is a planning estimate for one Rust TUI engineer with design review available, not a delivery promise. Budget **9–14 engineer-days** across seven independently reviewable changes. Do not bulk-migrate the rare screens before the pilot looks right in an actual terminal.

| Change / estimate | Work and owner | Exit evidence / dependency |
|---|---|---|
| **1 · Freeze the reference** · 1 day | UI + design: pin the baseline, fixture, theme and viewport. Extend `workspace/command_center_visual_tests.rs` only as needed for a contact sheet: roster, Home, selected detail, modal, chart and empty state. Use existing synthetic data and record the capture recipe. | Same screen twice under a fixed clock yields the same glyph/style cells. Attach old frames; inventory every surface against the existing panel ledger. No production paint changes. |
| **2 · Prove one screen** · 2–3 days | UI: deliver the 80×24 Agents slice in `workspace/command_center.rs` and `workspace/navigation.rs`. Introduce only roles/primitives used by that screen. Render footer keys independently, clarify tabs vs filters, remove the doubled wide seam. | Compare same-data before/after at 80×24 plus 60×18 and 120×24. Reviewers can point to the sole selection, active destination and pane edge in monochrome. If the visual reviewer prefers the old composition or cannot distinguish those states, refine this slice before porting it. Depends on 1. |
| **3 · Port Home and overlays** · 1–2 days | UI: apply shared rows/panes to `workspace/command_center/home.rs`; migrate `palette.rs`, `help.rs`, appearance picker and roster search. Build field/hint/dialog variants using existing commands. | Frame strip: unfocused → focused → edited → no matches → closed. Background cells restore exactly on close; hover, where supported, changes only the intended cells. Depends on 2. |
| **4 · Evidence surfaces** · 2–3 days | UI: migrate `workspace/inspector.rs`, `evidence_view.rs`, `operation_table.rs`, `permission_timeline.rs`, `findings.rs`, prompt and source readers. Standardize tables, trees, receipts, long text, loading/error notices and selection. | Same component styles on Activity, MCP, Traces, permission detail and source-reader samples; reproduced key/owner and privacy tests remain green. Depends on 2; coordinate shared parts with 3. |
| **5 · Charts and secondary surfaces** · 1–2 days | UI: `usage_chart.rs`, `metric_history.rs`, `workbench.rs` and `workbench/` (tasks, handoff, workflow, host, investigations, evaluations), plus `live_receiver.rs` and `live_receiver/`. Reuse the same shell, table, legend, field and footer primitives. | Contact sheet includes zero vs missing, archive vs live receiver, populated/empty workbench, chart/list and a destructive or confirmation state where one exists. Every ledger row has an owner and a migrated or explicitly not-applicable status. Depends on 3–4. |
| **6 · Terminal qualification** · 1–2 days | QA + UI: run the matrix below; fix border junctions, narrow text, palette contrast, hit rectangles and redraws. Use isolated fixture homes and separate color/no-color processes. | Attach style-cell diffs, real terminal pairs, regressions and any untested environment. No cosmetic change is accepted by updating snapshots alone. Depends on 2–5. |
| **7 · Ship and remove duplicates** · 1 day | Maintainer: remove superseded drawing helpers after their last caller migrates. Update the theme/help illustrations and add the component sheet to contributor docs. Keep old preference names readable. | Confirm release gates, link evidence in release notes, verify no new dependency or schema. Revert the last visual slice if necessary; no archive migration or user action to roll back. Depends on 6. |

## 5. What counts as finished

**Mechanical checks.** Use Ratatui `TestBackend` for glyph, foreground, background and modifier assertions; count terminal cells, not bytes. Pin fixtures for ordinary, selected, selected-but-unfocused, hovered where supported, editing, disabled, loading, failed, unknown and empty. Check that the separator occupies one column, selection occupies one row footprint, footer pairs never split, and a mouse target ends at its last painted cell. For resize, test 80→120→60→80 with a picker open and with a scrolled reader. Exercise CJK, a combining accent and a ZWJ emoji at the clipping boundary. Verify the old target and scroll anchor survive. Run color and `NO_COLOR` in fresh processes. Keep golden files small: representative elements plus a few composed screens; review every deliberate baseline change.

**Real-terminal and visual review.** Every PR includes its changed screen at 80×24 and the most stressful size, with identical data, font, zoom and theme before and after. At release, assemble a contact sheet: Home, Agents, inspector, palette, search, long reader, chart, empty and error states. Cover all five palettes in style tests; review Observation, Bright and monochrome contact sheets at actual size, plus a spot check of the other three themes. Check Linux direct and in tmux, and a supported macOS terminal. Review without relying on labels alone: can a reviewer distinguish selected row vs active tab vs filter? Do neighboring panes share a clean edge? Do key pairs and numeric columns align? Does the overlay look related to the screen beneath it? Shuffle baseline and candidate labels for an actual-size A/B comparison. Ask which frame feels more finished and why, before revealing the revisions. Record the preference and one precise reason about hierarchy, alignment or emphasis; a tie is a reason to revisit the pilot, not to propagate it. Capture disagreements as an exact screen, cell region and requested adjustment. Named design reviewer and maintainer sign off on the actual frames; automated tests do not certify taste.

**Performance and safety stop conditions.** Compare a warmed release build against the pinned baseline using the same roster fixture and terminal (at least 30 alternating samples per arm for selection, overlay open/close and resize). Record p50/p95 key-to-visible-frame, viewport, font, OS, emulator and build. Keep the [prepared-navigation target](cockpit-performance-plan.md) of 16 ms p95; if baseline already misses it, report that separately and block a reproducible regression beyond measurement noise. A settled screen must not acquire new periodic redraws. Block rollout for wrong-target input, missing qualifiers, clipped wide glyphs in supported configurations, false live/success styling, broken saved themes or private text in capture artifacts. An unavailable platform remains **not tested**, not passed.

### First implementation ticket: make one roster worth copying

**Scope:** `workspace/command_center.rs`, `workspace/navigation.rs`, `theme.rs`, the first actually shared helpers, and their UI tests. Keep totals, sorting, row identity, controls and footer capacity unchanged or better. Use the 80×24 pair above as the brief. Include a 120×24 capture showing the seam.

**Ready for review when:** active tab, active filter, focused selection and status use four distinguishable treatments in Observation and monochrome; the row carries the same data as baseline; the full keyboard hint pair is painted or omitted; pointer edge cells still map to the painted target. Attach the paired frames before moving on to Home or another pane. If there is time for only one PR after baseline capture, ship this one.

### Reproduce the baseline

From the repository root at the pinned revision, use a new temporary directory. The capture hook exports real Ratatui cells. Treat freezes of clock/age for future long-lived goldens as work in change 1, not as an existing guarantee.

```sh
frames=$(mktemp -d)
env -u NO_COLOR AGENTURM_UI_PREFERENCES=0 AGENTURM_UI_CAPTURE_DIR="$frames" \
  cargo test --locked -p agenturm-ui --lib command_center_pinned_frames_keep_tasks_and_controls_readable
NO_COLOR=1 AGENTURM_UI_PREFERENCES=0 AGENTURM_UI_CAPTURE_DIR="$frames" \
  cargo test --locked -p agenturm-ui --lib command_center_pinned_frames_keep_tasks_and_controls_readable
```

For migration PRs, run `cargo test --locked -p agenturm-ui`, then workspace formatting, Clippy and tests per the [workspace guide](rust-workspace-architecture.md). Reuse the [62-state panel ledger](usability/panel-ledger.html) for routes, the [compact-navigation contract](rfcs/rust-ui-compact-navigation.md) for established layout and the [filter fixture instructions](usability/filters.html) for a real PTY. The ledger is a coverage inventory, not a visual pass. This document is the blueprint; only the baseline, not the proposed UI, has been rendered by Agenturm here.
