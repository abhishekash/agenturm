# Agenturm provider evidence capability matrix

**Schema:** `agenturm-capability-matrix/1` · **Providers:** 6 · **Cells:** 78 · **Live-qualified cells:** 0

**Scope:** registered provider descriptors only. This report is metadata only: it does not probe provider installations, run adapters, or read operator configuration. `synthetic-only` is never `live-qualified`.

## Qualification provenance

| Provenance | Meaning |
| --- | --- |
| `live-qualified` | Explicit live qualification recorded for this dimension; never inferred from synthetic fixtures |
| `synthetic-only` | Exercised only with synthetic fixtures or descriptors; not live qualification |
| `unsupported` | Registered descriptor explicitly does not provide this dimension |
| `unknown` | Not established by the registered descriptor |

## Summary

| Provenance | Cells |
| --- | ---: |
| `live-qualified` | 0 |
| `synthetic-only` | 48 |
| `unsupported` | 15 |
| `unknown` | 15 |

## Evidence capabilities

| Provider | Origin | Prompts | Checks | Edits | Errors | Approvals | Workers | Usage | Revision evidence | Terminal handoff |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code (`example.rust-claude-harness`) | bundled | `synthetic-only` | `unsupported` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` |
| Codex (`example.rust-codex-harness`) | bundled | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` |
| Kiro (`example.rust-kiro-harness`) | bundled | `synthetic-only` | `unsupported` | `unsupported` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` |
| OpenCode (`example.rust-opencode-harness`) | bundled | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` | `synthetic-only` | `unsupported` | `unsupported` |
| Pi (`example.rust-pi-harness`) | bundled | `synthetic-only` | `synthetic-only` | `synthetic-only` | `synthetic-only` | `unsupported` | `synthetic-only` | `synthetic-only` | `unsupported` | `unsupported` |
| Synthetic configured provider (`fixture.capability-report.configured`) | configured | `synthetic-only` | `synthetic-only` | `unknown` | `unsupported` | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` | `unsupported` |

## Transport and platform

| Provider | Origin | Local collection | Broker collection | Linux platform | macOS platform |
| --- | --- | --- | --- | --- | --- |
| Claude Code (`example.rust-claude-harness`) | bundled | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |
| Codex (`example.rust-codex-harness`) | bundled | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |
| Kiro (`example.rust-kiro-harness`) | bundled | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |
| OpenCode (`example.rust-opencode-harness`) | bundled | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |
| Pi (`example.rust-pi-harness`) | bundled | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |
| Synthetic configured provider (`fixture.capability-report.configured`) | configured | `synthetic-only` | `unknown` | `synthetic-only` | `unknown` |

## Recorded limitations

| Provider | Dimension | Limitation | Meaning |
| --- | --- | --- | --- |
| Claude Code (`example.rust-claude-harness`) | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Codex (`example.rust-codex-harness`) | Approvals | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |
| Codex (`example.rust-codex-harness`) | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Codex (`example.rust-codex-harness`) | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Kiro (`example.rust-kiro-harness`) | Approvals | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |
| Kiro (`example.rust-kiro-harness`) | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Kiro (`example.rust-kiro-harness`) | Usage | Credit usage only | Records credit usage only; token usage is not captured |
| Kiro (`example.rust-kiro-harness`) | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Kiro (`example.rust-kiro-harness`) | Terminal handoff | No copy-resume command | No verified native resume command is offered for copy fallback |
| OpenCode (`example.rust-opencode-harness`) | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Pi (`example.rust-pi-harness`) | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Synthetic configured provider (`fixture.capability-report.configured`) | Approvals | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |

Descriptors describe registered reader capability at this repository revision. `unsupported` means the registered descriptor does not implement that evidence class; it is not a claim about every possible provider output.
