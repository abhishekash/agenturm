# Field tests for a live agent terminal

Use a disposable repo, inert sessions, and simulated decisions. Do not exercise real approvals or edit a user’s worktree. If the product is read-only, substitute *inspect original target* for *answer* and verify no mutating action appears. A paper prototype can validate reading order and labels, not key delivery, process survival, or latency.

## 1. Three-session interruption drill

Create A and B with the same title ("Fix parser") on different branches. C streams numbered lines. Use a fake input sink or PTY recorder per session so you can tell **where bytes actually went**, not just which pane looked selected.

| Step | Stimulus / operator action | Observable pass condition |
|---|---|---|
| 1 | Attach to A. Type `check ` without submitting. | Header names A; only A receives the text. |
| 2 | Emit request B/2/7 twice, then 1,000 numbered lines from C. Type `parser`. | One pending request. A’s draft is `check parser`; B and C received no typed bytes. |
| 3 | Open inbox using the host binding and preview request 7. Emit an unrelated alert. | Target remains B, run 2, request 7. Preview alone sends nothing. |
| 4 | Replace request 7 with 8 before committing the old decision. Attempt to confirm 7. | Zero replies to 8; no success banner for 7. Explain expiry or change and require a new review. In a read-only UI, both requests remain non-actionable. |
| 5 | Return via Back. | Same live A, same unfinished draft. If A ended meanwhile, show that instead; no other process receives the next key. |

Record the per-session inputs, request IDs/reply counts, and final focus owner. For an implementation, exercise the view with injected events and the real key-routing path; a static render assertion is insufficient. Repeat with the background events arriving on either side of the keypress.

## 2. Small, colorless, and similarly named

Use 80×24, monochrome, and keyboard only. Include two long names sharing the first 20 characters, a wide glyph, and a combining accent. Resize from 120×32 while a decision is open. Pass when the operator can distinguish the full target before acting, state is legible without hue, text does not overwrite adjacent cells, and focus and selection survive the resize. If the viewport is below the supported minimum, offer a readable fallback with an exit path.

## 3. Lost signal is not completion

Start a run, report working, disconnect the event source, then restore it. Deliver an old working event after a confirmed exit for that same run; start a fresh run under the same session. Pass when the disconnect shows stale/unknown evidence rather than success, old events do not revive the ended run, and the new run does not inherit its predecessor’s outcome or pending approval.

## 4. The reader outruns the renderer

Scroll to numbered line 42, pause follow, then emit 1,000 lines. Resize and open help while output continues. Pass when line 42 stays anchored if retained, help and Back still respond, and one explicit action returns to live output. Repeat with a deliberately small retention limit: if 42 is evicted the UI must say so. On a runnable build record viewport, output rate, key-to-visible-update time, and sample count. Set a latency budget for the supported machine before running; do not infer it from frame rate.

## 5. Disconnect, restart, retrieve

Detach the UI with its worker alive. Reopen it; verify identity before reattaching. Stop the worker and repeat with a saved checkpoint, then with history only. Search for the task by repo rather than provider. Pass when the offered action accurately distinguishes *reattach*, *resume*, and *view history*, and the user can verify the target before opening it.

## 6. Empty, filtered, and unavailable

Try a fresh workspace, a filter with zero matches, and a disconnected source with cached sessions. Pass when those show three different explanations and next steps (start or connect if allowed; clear filter; retry or read cached history). A failed connection must not erase history or imply “no sessions.”

## Record the result

For each relevant test, capture: build or prototype, viewport/terminal, authority mode, input sequence, expected vs. observed result, and evidence (recorded keys, event trace, or before/after frames). Mark *not run* when no suitable target exists. Block release for wrong-target input, false approval, or falsely reported success. Treat cosmetic defects separately so they cannot mask those failures.
