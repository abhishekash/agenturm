# Rust cockpit compact-navigation contract

## Goal

Keep the command center task-first. The view switcher is navigation, not a
workspace panel, and should not take more vertical space than its labels need.

## Home

**Home** is the attention-first destination in the command palette. **All
agents** keeps the full roster, including quiet or inactive sessions and its
existing filters, groups, numeric destinations, and pointer shortcuts.

- Row 1 names `Agenturm  Agents` and shows live or archive status. With a
  pending request, row 2 is `Needs you` and the first action starts on row 3.
  The remaining sections are `For review` and `Working`, in that order.
- Each selectable entry uses two lines: the action and right-aligned age,
  then project, provider, and task title. The selected entry has one leading
  marker and a contrasting surface, including reverse video with `NO_COLOR`.
  With limited space, shorten project metadata before sacrificing title space.
- At 120 columns and 32 rows or larger, show one adjacent preview and a single
  divider. At 120×32 the list is 65 columns and the preview is 55 columns
  including its divider. At 80×24 and 60×18 the list gets the full width and
  Enter opens inspection. Below 60×18, show the standard resize notice.
- Use one contextual footer, with no tab strip or separate count bars. The
  entire two-line entry is a pointer target, using the same combined index as
  keyboard selection. Headers, gaps, and the preview are not entry targets.
- A command appears only when available for display. Otherwise show the request
  kind, such as `Approval requested` or `Input requested`. An empty request
  list distinguishes `Checking requests`, `Request history incomplete`, and
  `No open requests`; an empty catalog says `No sessions discovered`.

## All agents contract

- The command-center view switcher occupies exactly one terminal row and has no
  enclosing box.
- At widths below 100 cells, show `1 Agents`, `2 Activity`, `3 MCP`, and the
  `: More views` affordance. At wider sizes, show the existing `1`–`7` root
  destinations as well. Existing extra destinations remain reachable as before.
- Preserve the established numeric view mapping, selection identity, sorting,
  evidence/status truth, prompt-history default, and all permission checks.
- At 120×32, 80×24, and 60×18, the task panel starts on row 5 (zero-based row
  4); the compact list remains readable and selected-task inspection continues
  through the existing Enter/Escape flow.
- At 80×24, the core tasks remain visible without scrolling. No status,
  relationship, permission, or prompt evidence is inferred to improve the
  layout.

This is a focused usability slice, not a redesign of the history/evidence
screens or the command-center row model. The task panel and its existing
responsive inspector behavior remain unchanged.

## Regression coverage

`command_center_pinned_frames_keep_home_*` renders the actual Home renderer
into Ratatui `TestBackend` buffers at 120×32, 80×24, and 60×18. It checks the
first action, section order, 65/55 split, footer, focus styles, a metadata-only
request, and a clipped command containing CJK and a combining mark. Use
`AGENTURM_UI_CAPTURE_DIR` to export terminal cells and run in a fresh process
with `NO_COLOR=1` for the monochrome variant:

```sh
AGENTURM_UI_CAPTURE_DIR=/tmp/agenturm-home-frames \
  cargo test --locked -p agenturm-ui command_center_pinned_frames_keep_home
AGENTURM_UI_CAPTURE_DIR=/tmp/agenturm-home-frames NO_COLOR=1 \
  cargo test --locked -p agenturm-ui command_center_pinned_frames_keep_home
```

`command_center_navigation_is_one_row_and_preserves_task_screen_budget` renders
the real command center into Ratatui `TestBackend` buffers at the three target
sizes. It asserts the visible navigation contract, single-row geometry, task
panel start, and compact task visibility. Existing command-center and workspace
tests continue to cover stable selection and keyboard navigation.
