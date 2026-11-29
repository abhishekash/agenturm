# Permission capture qualification

## Kiro: native comparison not yet run

This checkout was checked for `kiro-cli`, `kiro`, `q`, and `qchat`. None was available in the execution environment. The repository has synthetic Kiro replay coverage, but no versioned capture pairing the actual consent prompt with retained events for allow-once, denial, and retry. No live Kiro account or personal transcript was used. This is not a qualification of any Kiro client version.

| Evidence in the synthetic reader fixture | What it establishes | What it does not establish |
| --- | --- | --- |
| `pending_interaction` with `toolCallId` and an explicit integer `consentRound` | A waiting interaction and a distinguishable consent round within the recorded owner and turn | Prompt text, actor, capability scope, or an answer |
| `interaction_resolved` matching that call and round across checkpoint restore | The matching interaction closed | Whether anyone chose Allow or Deny, and whether execution followed |
| `tool_call` reporting `status: denied` and a later tool result | A reported denied operation; separately, the result of the matched operation | A user decision, a rule identity, or permission for a later retry |
| A missing `consentRound` handled by the legacy default | Compatibility with the legacy lifecycle reader | Proof that two retries are distinct rounds |

The synthetic expectation for an explicit matched closure without an answer is **Request closed · decision unobserved**. An unmatched resolution establishes no closure for the selected request. Request-only capture continues to show an open request or observed turn ending without guessing consent. No Kiro `PermissionDecision` should be synthesized from these fixtures.

The independent adapter’s explicit user/once decision is a synthetic contract check, not native qualification of Kiro, Codex, or any other provider.

## Reproduce the native comparison

Use a pinned Kiro version in a disposable profile and project. Perform a harmless operation against a dummy file. Record the displayed prompt and chosen action for allow-once and denial, then retry the denied operation. Retain only the minimized event fields that establish identity, actor, scope, answer and execution, independently. Compare the native prompt with the retained events after reopening the reader. Record the client version, platform and capture mode for each result; sanitize IDs and paths without changing their relationships. Run the translator tests without a live account after creating the minimized fixture.

The [roadmap’s five-second triage trial](local-agent-observability-roadmap.md#how-to-decide-whether-to-ship-it) is also a human acceptance gate, not a synthetic UI test. Home remains available from the palette; the default launch is not switched on the strength of fixture results.
