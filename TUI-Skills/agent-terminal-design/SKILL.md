---
name: agent-terminal-design
description: Design, implement, or review keyboard-first terminal UIs for supervising local coding agents. Use for session lists, attention queues, approval or diff views, attached shells, streaming logs, detach/resume flows, or lost focus under live updates. Produces cell-based layouts, key-routing rules, and testable interaction contracts; not for general CLI argument design or choosing an agent model.
---

# Design a terminal for supervising coding agents

A developer is composing a message in session A. Session B asks for permission. Session C prints a thousand lines. Design the interaction so the developer can **finish the sentence in A, inspect B, and get back to A**. If the UI cannot do that reliably, another panel or a brighter badge will not help.

## Start with one real task

1. Inspect the current screen, keybindings, session identity, event sources, and who owns actions. Trace one journey from noticing a request through returning to prior work. Name the operator, target, decision, and cost of a mistake. Do not start with a framework or color palette.
2. Determine what the product can **observe**, **open**, and **change**. In a read-only viewer, offer *Inspect* or *Open original session*, never a decorative *Approve*. A local UI does not imply local model inference, ownership of child processes, or permission to change a worktree.
3. Choose the output for the request. **Design:** show the smallest viable layout and its interaction contract. **Implement:** change the existing input, state, and rendering owners; add the tests this flow needs. **Review:** reproduce a failure and give the smallest repair and regression test. Do not build a new app to review an existing one.

## Make four decisions before drawing

| Decision | Rule | Example |
|---|---|---|
| What names the work? | Track session, run, and pending request by stable IDs; paths, labels, row numbers, and process IDs alone are not identities. | Two sessions may both be `Fix parser` on `main`. Display repo/branch plus a short distinguishing ID when needed. |
| What do we know? | Keep connection, task outcome, and requests separate. Require evidence for transitions. Use provider-reported events where available; qualify inference and show last observation when stale. | `Disconnected · last reported: working` is truthful. Silence, exit, or a restored layout alone does not mean the task succeeded. |
| Who gets the next key? | Exactly one owner: list, filter, inspector, dialog, or attached terminal. Background events may update the screen; they cannot take focus or select a new action target. | In the list, an arrow moves selection. Attached, it goes to the shell. Show the actual return chord; do not steal the shell’s Escape or Ctrl-C. |
| Who can perform the action? | Capture the workspace, session, run, and request at preview time. Revalidate through the existing action owner at commit. Reject expired or replaced requests; do not silently retarget. | If `request 7` is replaced by `request 8` during review, show **Request changed — review again**. Never approve 8 with a keystroke meant for 7. |

## Spend cells on the next decision

- **Start at 80×24 in monochrome.** Make task, distinctive workspace, state/reason, focus owner, and return path readable. Give the list or inspector the full width if both cannot fit. At a wider size, add a second pane only if both remain useful. Try names with wide glyphs, combining marks, and identical prefixes. Truncate by terminal cells, not bytes; expose the full target before a consequential action.
- **Give each signal one job.** `>` means selected; `ASK`, `ERR`, and `DONE` describe different states; `Keys: shell A` identifies who receives typing. Do not use the same highlight for all three. Use color as reinforcement. Align recurring fields; wrap the human question before truncating it. Drop borders and repeated metadata before dropping the reason someone is needed.
- **Give attention a destination.** Aggregate pending questions with their reason and origin. A new question changes a count, not the current selection. Opening the inbox is deliberate. Keep acknowledgement distinct from resolution; deduplicate repeats by request identity. If confirmation cannot be verified, show pending or unknown, not success.
- **Keep history still.** Follow new output only at the live edge. When reading older lines, anchor the visible content by record ID/offset and show `+N new · Follow`. Bound retained output; if the anchor expires, say so. Coalesce paints, not decisions or typed input. Check input latency during a flood before adding animations.
- **Design the way back.** On return, restore the prior filter, selected ID, draft, and scroll anchor where supported. If the target vanished, explain why; do not attach to the next row. Distinguish *Reattach live process*, *Resume conversation*, *View history*, and *Start new run*. Offer only the options backed by the current runtime. Search history by task or repo, not just provider; preview the workspace before opening a result.

## Deliver and verify

For a design or implementation, leave (1) a compact screen and its wide-screen change, (2) a mode/key map including back, (3) state → evidence → permitted action for the focal task, and (4) acceptance results. For a review, lead with the most consequential observed failure: **reproduction → expected vs. actual → impact → repair → retest**. Label checks *observed*, *failed*, *not run*, or *not applicable*; do not pass a behavior from a screenshot alone.

- Use the [worked design](references/worked-design.md) for a cell layout, a focus map, a recovery decision, and an example review finding. Adapt the choices; do not copy its keys over established bindings.
- Run the [field tests](references/field-tests.md) against a disposable workspace or a prototype with synthetic sessions. Start with test 1; select the remaining tests based on the feature. Treat wrong-target input or an unverified approval as a release blocker.
- Use the [project notes](references/project-notes.md) to trace a pattern to its source and see when not to borrow it. The skill itself needs no network access.
