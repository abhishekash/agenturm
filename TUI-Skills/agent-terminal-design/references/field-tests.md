# Field tests for a live agent terminal

Use a disposable repo, inert sessions, and simulated decisions. Do not exercise real approvals or edit a user’s worktree. A paper prototype can validate reading order and labels, not key delivery, process survival, or latency.

## 1. Three-session interruption drill

Create sessions A and B with the same title (“Fix parser”) on different branches. C streams numbered lines. Pick the path the product supports:

- **Read-only inspection:** Select A. Emit B/run 2/request 7, then replace it with request 8 while C streams. The selection stays on A until you navigate. Open the current request and verify that its detail identifies B/run 2/request 8. There is no reply control, inspecting changes nothing, and Back restores A. Use a decision recorder if the fixture exposes one; do not require a shell or a reply service to test a viewer.
- **Input routing:** Run steps 1–3 and 6 with a fake input sink or PTY recorder per attached session to verify **where bytes went**. If the product has no approvals, use an ordinary notification in place of the request.
- **Approval decisions:** Run steps 3–5 with an inert decision recorder and a way to delay its acknowledgement. If there is no shell, start from the roster with B/2/7 pending. If the product supports both typing and approvals, run the whole table in order.

| Step | Stimulus / operator action | Observable pass condition |
|---|---|---|
| 1 | Attach to A. Type `check` and a space without submitting. | Header names A; only A receives the text. |
| 2 | Emit request B/2/7 twice, then 1,000 numbered lines from C. Type `parser`. | One pending request. A’s draft is `check parser`; B and C received no typed bytes. |
| 3 | Open inbox using the host binding and preview request 7. Emit an unrelated alert. | Target remains B, run 2, request 7. Preview alone sends nothing. |
| 4 · Stale | Replace B/2/7 with B/2/8, then try to confirm the old preview. | The decision recorder is empty. No success is shown; the UI explains the change and requires a fresh review. |
| 5 · Current | Reopen B/2/8, inspect its scope, and approve it once. Hold the fixture’s acknowledgement, then release it. | The recorder contains exactly one applied decision: **allow B/2/8**. None applied to 7, A, or C. The UI reports no success while confirmation is withheld and shows the request resolved after acknowledgement. |
| 6 | Return via Back. | Same live A, same unfinished draft. If A ended meanwhile, show that instead; no other process receives the next key. |

Record the per-session inputs, request IDs/reply counts, and final focus owner. For an implementation, exercise the view with injected events and the real key-routing path; a static render assertion is insufficient. Repeat with the background events arriving on either side of the keypress.

## 2. Small, colorless, and similarly named

Use 80×24, monochrome, and keyboard only. Include two long names sharing the first 20 characters, a wide glyph, and a combining accent. Resize from 120×32 while the target detail is open. Pass when the operator can distinguish the full target before acting, state is legible without hue, text does not overwrite adjacent cells, and focus and selection survive the resize. If the viewport is below the supported minimum, offer a readable fallback with an exit path.

## 3. Lost signal is not completion

Start a run, report working, disconnect the event source, then restore it. Deliver an old working event after a confirmed exit for that same run; start a fresh run under the same session. Pass when the disconnect shows stale/unknown evidence rather than success, old events do not revive the ended run, and the new run does not inherit its predecessor’s outcome or pending approval.

## 4. The reader outruns the renderer

Scroll a synthetic log so numbered line 42 is at the top. Resize, open help, then go Back. Pass when the reader returns to the same line. For a static history viewer, stop here.

For streaming output, repeat with follow paused and append 1,000 lines while navigating. Line 42 should stay anchored if retained, keys should respond, and one explicit action should return to live output. Repeat with a small retention limit: if 42 is evicted the UI must say so. Set a key-to-visible-update latency budget for the supported machine before running; record the viewport, output rate, measured latency, and sample count.

## 5. Disconnect, restart, retrieve

Detach the UI with its worker alive. Reopen it; verify identity before reattaching. Stop the worker and repeat with a saved checkpoint, then with history only. Search for the task by repo rather than provider. Pass when the offered action accurately distinguishes *reattach*, *resume*, and *view history*, and the user can verify the target before opening it.

## 6. Empty, filtered, and unavailable

Try a fresh workspace, a filter with zero matches, and a disconnected source with cached sessions. Pass when those show three different explanations and next steps (start or connect if allowed; clear filter; retry or read cached history). A failed connection must not erase history or imply “no sessions.”

## Record the result

For each relevant test, capture: build or prototype, viewport/terminal, authority mode, input sequence, expected vs. observed result, and evidence (recorded keys, event trace, or before/after frames). Distinguish a failed check from one you could not run. If the tested behavior matches the expectation, record the evidence as a pass. Block release for wrong-target input, false approval, or falsely reported success. Treat cosmetic defects separately so they cannot mask those failures.
