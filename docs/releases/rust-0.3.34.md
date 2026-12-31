# Agenturm Rust 0.3.34

## Classic Agents restored as the default

This hotfix restores the classic Agents roster and keyboard workflow as the
default for `agenturm` and saved-history launches. The 0.3.33 decision-first
Home shipped as the default without the real developer pilot, and its summary
view did not provide the familiar roster experience for existing histories.

- `agenturm` opens the classic Agents roster again.
- The decision-first Home remains available for evaluation with:

  ```sh
  AGENTURM_DECISION_HOME=1 agenturm
  ```

- `AGENTURM_CLASSIC_HOME=1` remains supported as an explicit classic override
  and takes precedence when both switches are present.
- `AGENTURM_EVIDENCE_INBOX=1` keeps the older opt-in review inbox.
- `Esc` from the opt-in decision Home still returns to classic Agents.

No stored history, content grant, saved preference or review sidecar was
deleted or rewritten by 0.3.33. Existing 0.3.30–0.3.33 histories need no
migration; review sidecars remain additive local files and are used only when
the decision Home is opted into.

## Retained fixes

The evidence review, progressive loading and live-refresh work, failure-triage
improvements, and explicit storage cleanup/conditional compaction from 0.3.33
remain available through their existing paths and the opt-in decision Home.
The classic Agents workflow keeps the familiar roster, filters, inspector and
keyboard controls.

## Upgrade

Quit older cockpits and stop older collectors before replacing the binary or
rerunning the installer. Confirm `agenturm --version` reports `agenturm 0.3.34`.
See the [install guide](../install.html) and [usage guide](../usage.html) for
installation, classic default operation and the opt-in decision Home.

Human blinded developer pilot and native qualification remain separate open
gates; this hotfix does not claim human productivity or live-provider evidence.
