# Prompt navigation and mouse input

## Changes

The inline prompt reader previously consumed section-navigation keys and removed the visible navigation tabs from mouse hit testing. Reading a prompt therefore trapped keyboard focus and made the tabs appear unresponsive.

- Tab / Shift+Tab and Ctrl+Left / Ctrl+Right switch inspector sections while a prompt is displayed or loading.
- Root destination shortcuts and visible navigation tabs remain available outside the request chooser.
- Leaving Prompts clears the reader and supersedes its pending read. Late prompt delivery cannot replace the destination view.
- Clicking a request row reads that exact request. The compact request header opens its chooser, whose rows are also clickable.
- The mouse wheel scrolls the prompt reader. Help and palette overlays block clicks into the underlying prompt.
- The full-screen private-content modal retains its existing input precedence.

## Validation

Regression coverage exercises 60-, 80-, and 120-column layouts; forward/backward keyboard section changes; pointer section/root navigation; request selection and scrolling; compact chooser selection; modal isolation; and cancellation of a deliberately stalled prompt read with rejected late delivery.

Run `cargo test -p agenturm-ui --locked`, `cargo clippy -p agenturm-ui --all-targets --locked -- -D warnings`, and `cargo fmt --all -- --check`.

These are synthetic event/render tests, not a claim of manual verification on every terminal emulator. `AGENTURM_NO_MOUSE=1` intentionally disables terminal mouse capture; remove that setting to use mouse input.
