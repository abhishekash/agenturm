# Agenturm usability challenge: explain the work, not the database

## Assignment

Act as a first-time operator, a returning reviewer, and the next agent taking over their work. Use the real Agenturm binary. Try to prove the cockpit can answer **who needs me, for what task, what happened, what proves it, and what can I do next?** Then try to disprove every answer. Test the default path before using shortcuts. Deliver the bad news even if all existing tests pass.

Agenturm observes. Do not ask it to grant approval, drive someone’s terminal, execute a recorded command, create a worktree, or send a prompt. An honest route back to the originating runtime is a useful outcome. An unavailable detail must not become an invented one.

## Ten comparison tasks

These are readings of upstream READMEs, not installations, competitor scores, or a star-count ranking. Run the challenge in the last column **in Agenturm**.

| Upstream source at the inspected revision | Useful interaction | Challenge |
| --- | --- | --- |
| [herdr](https://github.com/herdrdev/herdr/tree/e8d7d9705a7a2c89cef4dd42079379f05685af87) | Working, blocked and idle are distinct after detaching. | Reopen history: identify a recorded pending request without treating an old run or silent adapter as live. |
| [cmux](https://github.com/manaflow-ai/cmux/tree/283fd459f6fa1ed5975741c3adbbd5da90d4ecb8) | A notification leads to a specific pane; sidebar gives branch and context. | From a crowded roster, reach the affected task and decision without copying a key or relying on color. |
| [Vibe Kanban](https://github.com/BloopAI/vibe-kanban/tree/399a8580329e4832a136423c1a6507f7cda584d9) | Issue, workspace, branch and diff make a review intelligible. | Trace a saved task to the correct turn; a passing check **before** a later edit must not certify that edit. |
| [Gas Town](https://github.com/gastownhall/gastown/tree/94cc82289d2ead275a62e1db4ef1d4ada4a1f98e) | Git-backed work and handoffs survive restart. | Close the cockpit. From retained facts alone, write a handoff with goal, last action, blocker, next step and uncertainty. |
| [Paradev (formerly Superset)](https://github.com/ParadevAI/Paradev/tree/3b7eb11e8b5ad77e98e6e3167d67985a9a97b43c) | Parallel tasks run in separate worktrees. | Give two sessions the same title or native ID. Distinguish their project/source or say they are ambiguous; never mix their evidence. |
| [OpenRig](https://github.com/mvschwarz/openrig/tree/f6ccabd327b98fee96d20475539bc03ddb684f98) | Teams have persistent roles and owned work. | Distinguish a parent from a confirmed worker. If the role or relationship is missing, do not infer it from a similar name. |
| [Claude Squad](https://github.com/smtg-ai/claude-squad/tree/070eb9387cda2be2e64aa1a32ee81be160c457a1) | A terminal reviewer can inspect isolated changes. | Using only the keyboard, explain the last read, change or check and its result; return to the same selection. |
| [TUIOS](https://github.com/Gaurav-Gosain/tuios/tree/070b885137f74d8f9476b6b2c2b8abca68ac0889) | The inbox collects approvals, questions and errors. | Distinguish requested, decided, closed without a known decision, and actually executed. A retry is a separate attempt. |
| [Agent of Empires](https://github.com/agent-of-empires/agent-of-empires/tree/f80442eab881e1a9f323db951c54ea02a81121b8) | Sessions remain identifiable across branches and reconnects. | Switch project, narrow terminal, then return: can the reviewer still identify the session and whether evidence is current? |
| [Codeg](https://github.com/XinTaoFei/codeg/tree/c38fc4d0e21dc0db7d9dd5ce62767d693f2984b3) | Search across histories, hand context to another agent, inspect tool cards. | Find the same run from the TUI and a read-only skill. Agent output must retain exact scoped references; a display name is never a join key. |

## Ground truth and hostile inputs

1. Use a disposable HOME, XDG state, local SQLite and synthetic records. Never open the operator’s transcripts, alter a service, grant access to make a test pass, or publish a payload. Exercise normal adapters/admission as well as fixtures for sparse, unsupported, and partial evidence.
2. Include an opaque UUID session, opaque turn/call/trace/span IDs, shared IDs under different sources, a missing name, duplicate titles, long and Unicode labels. Include a tool invocation against `/tmp/pi-clipboard-bce737f5-19c9-4eb8-88b2-364d2bb58c31.png`, a command with an outcome, a failure/retry, and a private argument that must not appear outside its gate. Record separately what is native, what was admitted, and what is display-authorized.
3. For each tool ask: **when, which tool, what operation, on what meaningful target, with what reported result?** “Read · clipboard image · succeeded · 2 min ago” is acceptable **only if all four facts are public and evidenced**. Otherwise say e.g. “Read requested · target not shared · result not recorded.” Never guess image contents, command arguments, branch, success, or approvals. Do not replace one opaque string with a shorter opaque string.
4. Preserve useful numbers: elapsed time plus unit, counts with denominators, exit codes, token amounts, measurements with units, and named source-backed versions. Reject naked nanosecond timestamps, hash suffixes as names, `/tmp` artifacts as goals, cursor strings and storage keys in ordinary views. An explicitly chosen exact-evidence/raw reader or machine result is different; label it and do not alter its source text.

## Traverse and interrogate

- Inventory every numbered root, unnumbered Home/Operations/Usage, both Today and History, selected-session inspector tabs, and contextual readers, help, filters, chooser, request/permission, review, investigation, task/handoff and telemetry drilldowns. Track default/local, archive, live/remote and platform-only coverage separately. Do not mark a hidden, empty, loading or unreachable panel as passed.
- At each panel record: entry keys, viewport, scope, purpose, actual visible excerpt, label for the selected subject, timestamp semantics, evidence/coverage, useful next action, result, proposed change and a retestable acceptance condition. Compare 80×24 and wide; also squeeze to 60×18, navigate, resize while focused and return. Test search with no match, bounded pages, empty sources, revoked/private evidence and live changes while reading.
- Run the operator journeys: find who is blocked; tell approval from execution; reconstruct a tool call; compare check versus later edit; follow only a proven worker; distinguish same-name work; read the original prompt intentionally; explain an error, a trace, a metric and usage; leave and independently reconstruct a handoff. Measure keys/time-to-evidence separately from human comprehension.
- Run the agent journeys with explicit archive scope and public CLI/versioned JSON: enumerate, select, get bounded evidence, attribute tool/MCP/check/telemetry outcomes, disclose missing facts, pass exact references to another reader. Test empty, collision and multi-page cases. No screen scraping, direct database queries, broad private export, terminal escape execution, or permission changes. If the CLI cannot answer a panel question, name that gap.

## Decision and required output

**Human gate:** zero opaque identifiers or path-only labels on ordinary screens, including inspector headers, detail rows, footers and overlays. No decision may require memorizing a number. A stranger should name the task, action and outcome or explain why each is unknown. **Agent gate:** identities remain exact, bounded, source-scoped and machine-readable; absence is qualified. **Privacy gate:** no raw payload disclosure to improve labels. One cross-session attribution or private disclosure blocks release; an honest empty state is preferable to manufactured detail.

Deliver a reproducible test/fixture, a panel-by-panel evidence ledger and a ranked backlog (impact, owner and pass criterion). Distinguish reproduced defects, code-inspected risks, fixture limitations and participant-only questions. Supply an invokable repository skill and test it on the same history. Record the commit, environment, commands, screen sizes, what ran and what did not. Follow up with blinded humans: give them goals, not key bindings; score correctness, wrong-run selection, time to decision and recovery. Automated terminal replay is not a participant study.
