# Worked design: answer a question without losing your place

**Job:** A developer has three sessions on a laptop. They want to see what needs a decision, read the exact change, and get back to an unfinished message. This example assumes the UI can inspect all three sessions but can answer only requests explicitly delegated to it. The sample keys are choices for this design, not universal conventions.

## Small screen: one active surface

A compact roster at 80 columns. Blank rows are omitted. The header names the **input owner**; the marker identifies a **selected row**; neither denotes urgency.

```text
Sessions 3                                      Inbox 1       Keys: list
  TASK                  WORKSPACE              STATE
> Fix parser            cli/parse-a #A         WORK   tests running
  Fix parser            cli/parse-b #B         ASK    modify fixture?
  Build docs            web/docs    #C         WORK   building site

Enter inspect   a attach   / filter   i inbox   ? keys
```

At this width the inbox opens full screen; selecting an item opens a detail view. Opening it is not consent. The default action in a decision view is **Back**, not **Allow**. Show the full target; wrap the question and scroll the diff independently of the footer.

```text
Inbox / Request 7                                        Keys: decision
Fix parser   cli/parse-b   session B   run 2
Allow one edit to tests/fixtures/parser.json?
Requested by: fixture updater       Scope: this edit only

- "allow_empty": false
+ "allow_empty": true

v full diff   y allow once   n deny   Esc back
```

**Wide screen:** At 120 columns, try a 43-cell roster, a one-cell divider, and 76 cells for detail. Keep the roster highlight when the inspector owns the keys. If either pane cannot show the action target and its state, use the single-pane design instead. At narrower widths drop the state explanation from inactive rows before clipping the selected workspace. Preserve the full identity and reason in detail. Do not make hidden columns the only way to distinguish two sessions.

## Who receives the next key?

| Mode | Input owner and local keys | Return behavior |
|---|---|---|
| List / filter | List: arrows select; Enter inspects. In filter, printable characters edit the query; Escape ends editing. An alert only updates the count. | Remember query and selected ID. If the item disappears, show that fact before another attach. |
| Attached shell | Shell receives text, paste, arrows, Escape, Ctrl-C. A documented host prefix opens navigation; support passing a literal prefix through. | Host prefix then `i` opens the inbox. Back restores this same shell if still live; never buffer arbitrary input for a later reconnect. |
| Inbox / decision | List pending requests by identity. Enter previews; in decision mode only, explicit keys resolve one request. Use backend confirmation to clear it. | Escape goes up one level. Closing inbox returns to the initiating view. If a request expires, disable its actions and explain. |
| Diff / log | Scrolling pauses follow. Show a count, not a moving wall of text. The follow command goes to the live edge. | Back restores the requesting view, target, and position. |

**Authority fork:** If only a screen scrape suggests B needs approval, show `Possible prompt · inspect B`. Do not synthesize a permission decision by sending “y” to a terminal. If an enabled connector supplies a verifiable request and an authorized reply capability, the scoped decision view above is appropriate. A worktree isolates files; it is not a permission boundary.

## On the next morning

| Evidence available for yesterday’s search result | Label and offered action |
|---|---|
| Session B’s worker is confirmed live | **Reattach** to that verified worker. |
| Worker is gone; a matching native conversation checkpoint exists | **Resume conversation**. State that this starts a new process using saved context. |
| Only stored messages or a diff remain | **View history**. Offer **Start new run** separately, with the destination shown. |
| The machine cannot be reached | **Connection unknown · retry**. Let the user inspect cached evidence with its timestamp. |

## Example review finding

**Repro:** Select B in an inbox sorted by newest event. A newer request arrives for A just before pressing Enter. **Observed in this hypothetical design:** row 0 now opens A. **Impact:** a correct keystroke reaches the wrong task. **Repair:** anchor selection by request ID, not row; if the ID disappears, show “Request no longer pending.” Bind any subsequent action to the reviewed request. **Retest:** inject a different request *and* a replacement for B’s request between preview and confirm. Neither may receive a reply intended for the old request.
