# Agenturm runtime compatibility matrix: release vs candidate

**Report date:** 2026-12-30  
**Schema:** `agenturm-decision-compatibility/1`  
**Candidate:** `9d65937d` (workspace version 0.3.32, unreleased evidence-review base)  
**Release:** Rust `0.3.32` (`rust-v0.3.32` @ `534cfb61`)  
**Pinned ER capability report:** 6 providers · 78 cells · **0 live-qualified**  
**Last live qualification:** `never` for every runtime, category and cell in this report.

**Scope and method:** This is an offline, metadata-only matrix generated from the bundled capability descriptors (`crates/plugins/harnesses/*/src/capability.rs`), their tracing setup descriptors (`tracing_setup.rs`), the registered configured-provider fixture (`crates/test-support/fixtures/capability_report/configured_provider.json`), and the synthetic OpenCode 2.2.5 native fixture. It does not probe installed runtimes, read native transcripts or operator configuration, run adapters, execute checks, or contact a network. Synthetic fixtures and descriptors are never live qualification. Kiro native permission capture remains unrun and no `PermissionDecision` is inferred.

## Status rules and provenance

Status is derived from descriptor provenance, qualification date and the last recorded live result. The live-qualification ledger is empty at this pinned base, so every `last live` is `never`. Unqualified or untested cells stay `unknown`, never green.

| Status | Derivation | Candidate cells | Release cells |
| --- | --- | ---: | ---: |
| `supported` | Explicit `live_qualified` provenance and dated live result, no limitations | 0 | 0 |
| `partial` | Explicit `live_qualified` provenance and dated live result with recorded limitations | 0 | 0 |
| `unsupported` | Registered descriptor (or tracing setup descriptor for native OTLP) explicitly does not provide it | 8 | 0 |
| `unknown` | No recorded live result/date, including `synthetic-only`, unestablished, omitted or untested; never promoted to supported | 55 | 63 |

| Provenance | Meaning |
| --- | --- |
| `live-qualified` | Explicit live qualification recorded for this exact dimension; current cells: 0 |
| `synthetic-only` | Exercised only with synthetic fixtures or descriptors; not live qualification |
| `unsupported` | Registered descriptor explicitly does not provide this dimension |
| `unknown` | Not established by the registered descriptor |
| `tracing-setup-only` | Tracing setup descriptor present for a verified version; never a live qualification |
| `setup-unavailable` | Tracing setup descriptor explicitly unavailable (Kiro) |
| `not-in-descriptor` | No corresponding descriptor or setup field registered |
| `receiver-contract` / `boundary` | Documented generic local OTLP receiver boundary; not a runtime provider descriptor |
| `no-release-record` | Release tag predates the ER capability descriptors and has no recorded live result |

## Release vs candidate

| Comparison | Release 0.3.32 | Candidate 9d65937d |
| --- | --- | --- |
| Source tag / revision | `rust-v0.3.32` @ `534cfb61` | `9d65937d` (workspace version 0.3.32) |
| ER capability descriptors | Not present at release tag | 5 bundled + 1 configured fixture |
| ER descriptor cells | No release descriptor record | 78 cells; 48 synthetic-only, 15 unsupported, 15 unknown, **0 live-qualified** |
| 9-category matrix statuses | 0 supported, 0 partial, 0 unsupported, 63 unknown | 0 supported, 0 partial, 8 unsupported, 55 unknown |
| Kiro native permission capture | Unrun (`unknown`) | Unrun (`unknown`) |
| Last live qualification | `never` | `never` |

Candidate descriptors are not retroactively attributed to the release: every release cell stays `unknown` because the release tag has no capability descriptor record and no live qualification is recorded.

## Runtime × version × binary

| Runtime | Provider ID | Origin | Version | Runtime binary | Version source | Discovery root | Last live |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code | `example.rust-claude-harness` | bundled | 2.1.331 | `claude` | tracing setup descriptor | `CLAUDE_CONFIG_DIR / .claude` | never |
| Codex | `example.rust-codex-harness` | bundled | 0.172.0 | `codex` | tracing setup descriptor | `CODEX_HOME / .codex` | never |
| Kiro | `example.rust-kiro-harness` | bundled | unqualified | `kiro-cli` | no qualified version recorded (read-only) | `KIRO_HOME / .kiro` | never |
| OpenCode | `example.rust-opencode-harness` | bundled | 2.2.5 | `opencode` | tracing setup descriptor and synthetic OpenCode fixture | `OPENCODE_CONFIG_DIR / .config/opencode` | never |
| Pi | `example.rust-pi-harness` | bundled | 1.7.0 | `pi` | tracing setup descriptor | `PI_CODING_AGENT_DIR / .pi/agent` | never |
| Synthetic configured provider | `fixture.capability-report.configured` | configured | fixture (synthetic) | `n/a (fixture JSON)` | registered configured provider fixture | `fixture (no runtime root)` | never |
| OTLP boundary | `boundary.otlp-http` | boundary | any OTLP/HTTP | `agenturm run / serve-traces` | receiver contract and usage guide | `loopback OTLP/HTTP` | never |

Versions are the tracing setup descriptor's verified versions, not live reader qualifications; the native reader itself is version-unqualified. OpenCode's synthetic fixture confirms 2.2.5. Kiro has no qualified version and appears read-only.

## Coverage category mapping

| Category | ER dimension / source | Coverage meaning |
| --- | --- | --- |
| Discovery | `local_collection` | Mapping proxy: ER local_collection descriptor; discovery roots come from the tracing setup descriptor. |
| Prompt | `prompts` | ER prompts: user prompt references or verified prompt text. |
| Commands / checks | `checks` | ER checks: typed check outcomes only; raw command capture is not separately qualified. |
| Edits | `edits` | ER edits: reported file edit or file change metadata. |
| Failures | `errors` | ER errors: recorded failures, errors or diagnostics. |
| Permissions | `approvals` | ER approvals: native approval/input requests and explicit decisions. |
| Workers | `workers` | ER workers: delegated worker identity/relationship. |
| Usage | `usage` | ER usage: recorded token, credit or reported-cost usage. |
| Native OTLP | tracing setup descriptor + receiver contract | Tracing setup descriptor plus documented receiver contract (not an ER capability dimension). |

## Candidate matrix (`9d65937d`)

Cell format: status (provenance; last live) with recorded limitations or notes. Every cell's last live date is `never`.

| Runtime · version · binary | Discovery | Prompt | Commands / checks | Edits | Failures | Permissions | Workers | Usage | Native OTLP |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code · 2.1.331 · `claude` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance tracing-setup-only; last live never) — native beta tracing exporter; verified setup version 2.1.331 (not live qualification); other versions require qualification |
| Codex · 0.172.0 · `codex` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) [limitations: requests-without-decision] | **unknown** (provenance synthetic-only; last live never) [limitations: relationship-only] | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance tracing-setup-only; last live never) — native OTLP/HTTP trace and metrics exporters; verified setup version 0.172.0 (not live qualification); other versions require qualification [limitations: short-lived sessions may exit before batched export arrives] |
| Kiro · unqualified · `kiro-cli` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unsupported** (provenance unsupported; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) — native permission capture unrun [limitations: requests-without-decision] | **unknown** (provenance synthetic-only; last live never) [limitations: relationship-only] | **unknown** (provenance synthetic-only; last live never) [limitations: credit-usage-only] | **unsupported** (provenance setup-unavailable; last live never) — Trace setup unavailable |
| OpenCode · 2.2.5 · `opencode` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) [limitations: relationship-only] | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance tracing-setup-only; last live never) — local server plugin; structural span and count measurement; verified setup version 2.2.5 (not live qualification); other versions require qualification [limitations: structural spans/measurements only; no prompt text, arguments, or tool results] |
| Pi · 1.7.0 · `pi` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) [limitations: relationship-only] | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance tracing-setup-only; last live never) — local extension; structural span and duration measurement; verified setup version 1.7.0 (not live qualification); other versions require qualification [limitations: structural spans/measurements only; no prompt text, arguments, or tool results] |
| Synthetic configured provider · fixture (synthetic) · `n/a (fixture JSON)` | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance unknown; last live never) | **unsupported** (provenance unsupported; last live never) | **unknown** (provenance synthetic-only; last live never) [limitations: requests-without-decision] | **unknown** (provenance unknown; last live never) | **unknown** (provenance synthetic-only; last live never) | **unknown** (provenance not-in-descriptor; last live never) — no native tracing setup descriptor in registered configured fixture |
| OTLP boundary · any OTLP/HTTP · `agenturm run / serve-traces` | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance boundary; last live never) — not a runtime provider descriptor | **unknown** (provenance receiver-contract; last live never) — loopback OTLP/HTTP traces/logs/metrics (protobuf/JSON); narrow structural span projection; payload/log capture separately permissioned |

## Release matrix (`0.3.32`)

The `rust-v0.3.32` tag predates the ER capability descriptors. No release descriptor record or live qualification exists, so every category is `unknown` with provenance `no-release-record` and last live `never`.

| Runtime · version · binary | Discovery | Prompt | Commands / checks | Edits | Failures | Permissions | Workers | Usage | Native OTLP |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code · 2.1.331 · `claude` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| Codex · 0.172.0 · `codex` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| Kiro · unqualified · `kiro-cli` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| OpenCode · 2.2.5 · `opencode` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| Pi · 1.7.0 · `pi` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| Synthetic configured provider · fixture (synthetic) · `n/a (fixture JSON)` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |
| OTLP boundary · any OTLP/HTTP · `agenturm run / serve-traces` | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) | **unknown** (provenance no-release-record; last live never) |

## Recorded limitations and caveats

| Runtime | Dimension | Limitation | Meaning |
| --- | --- | --- | --- |
| Claude Code | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Codex | Permissions | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |
| Codex | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Codex | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Kiro | Permissions | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |
| Kiro | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Kiro | Usage | Credit usage only | Records credit usage only; token usage is not captured |
| Kiro | Terminal handoff | Locate requires Linux | Verified live terminal locate is available on Linux only |
| Kiro | Terminal handoff | No copy-resume command | No verified native resume command is offered for copy fallback |
| OpenCode | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Pi | Workers | Relationship only | Worker relationship or identity only; spawn and launch facts are not captured |
| Synthetic configured provider | Permissions | Requests without decision | Requests or closures are recorded, but no explicit decision is captured |

**Kiro native permission capture unrun:** synthetic replay establishes matched request closure and requests without decision only. No native allow-once, denial or retry transcript exists; Kiro permissions remain `unknown` and no `PermissionDecision` is inferred.

| Runtime | Version | Binary | Native OTLP status | Provenance | Setup note |
| --- | --- | --- | --- | --- | --- |
| Claude Code | 2.1.331 | `claude` | unknown | tracing-setup-only | native beta tracing exporter; verified setup version 2.1.331 (not live qualification); other versions require qualification |
| Codex | 0.172.0 | `codex` | unknown | tracing-setup-only | native OTLP/HTTP trace and metrics exporters; verified setup version 0.172.0 (not live qualification); other versions require qualification |
| Kiro | unqualified | `kiro-cli` | unsupported | setup-unavailable | Trace setup unavailable |
| OpenCode | 2.2.5 | `opencode` | unknown | tracing-setup-only | local server plugin; structural span and count measurement; verified setup version 2.2.5 (not live qualification); other versions require qualification |
| Pi | 1.7.0 | `pi` | unknown | tracing-setup-only | local extension; structural span and duration measurement; verified setup version 1.7.0 (not live qualification); other versions require qualification |
| Synthetic configured provider | fixture (synthetic) | `n/a (fixture JSON)` | unknown | not-in-descriptor | no native tracing setup descriptor in registered configured fixture |
| OTLP boundary | any OTLP/HTTP | `agenturm run / serve-traces` | unknown | receiver-contract | loopback OTLP/HTTP traces/logs/metrics (protobuf/JSON); narrow structural span projection; payload/log capture separately permissioned |

## Offline drift checks

The refresh script runs these checks offline against the registered configured fixture, the bundled descriptors, the synthetic OpenCode fixture and the committed ER matrix. Changed record shapes and missing required fields are rejected; omitted dimensions expand to explicit `unknown`, never green. `--check` also verifies that both committed documents match the regenerated output.

```text
$ python3 -B scripts/usability/decision_compatibility.py --check
drift-check: registered capability fixture valid: fixture.capability-report.configured (13 dimensions)
drift-check: registered runtimes present: Claude Code, Codex, Kiro, OpenCode, Pi (5 bundled) + configured fixture + OTLP boundary
drift-check: changed record shape rejected (descriptor dimensions mapping): dimensions must be a list
drift-check: changed record shape rejected (descriptor unknown field): unexpected field: raw_path
drift-check: changed record shape rejected (native session_v2 mapping): rows.session_v2 must be a list
drift-check: missing required field rejected (descriptor): dimensions[0].provenance
drift-check: missing required field rejected (descriptor): display_name
drift-check: missing required field rejected (native fixture): rows.session_v2[0].version
drift-check: omitted dimension remains unknown: prompts (provenance unknown, never live)
drift-check: omitted dimensions expand to 13 explicit unknown cells (0 supported)
drift-check: ER capability summary matches committed matrix: 6 providers, 78 cells, 0 live-qualified, 48 synthetic-only, 15 unsupported, 15 unknown
drift-check: bundled capability summary: 5 providers, 65 cells, 0 live-qualified
drift-check: OpenCode synthetic version fixture matches tracing setup: 2.2.5
drift-check: Kiro permissions remain unknown: synthetic-only, requests-without-decision, native permission capture unrun
drift-check: candidate 9-category matrix: 7 rows, 0 supported, 0 partial, 8 unsupported, 55 unknown; last live never for all cells
drift-check: release 0.3.32 9-category matrix: 7 rows, 0 supported, 0 partial, 0 unsupported, 63 unknown; no release descriptor record, last live never
drift-check: committed decision-compatibility docs match generated markdown/html
```

## Refresh and recording live results

Run offline from the repository root (Python standard library only):

```sh
python3 -B scripts/usability/decision_compatibility.py --write
python3 -B scripts/usability/decision_compatibility.py --check
```

The script's live-qualification ledger is empty, so zero cells are `supported` or `partial`. A live result must be recorded explicitly with runtime/version/binary, category, date, result and evidence basis; native results are recorded by the native qualification work. Until such a dated result is present, unqualified and untested cells remain `unknown`. Do not hand-edit the generated documents: refresh them from the descriptors and fixtures.

## Boundaries and related documents

- [Pinned ER provider capability matrix](2026-12-30-provider-capability-matrix.md)
- [ER-12 integration qualification](2026-12-30-evidence-review-integration-qualification.md)
- [Evidence review operator guide](../usability/evidence-review-operator-guide.md)
- [Usage guide](../usage.md)
- [Kiro permission qualification](../rfcs/local-agent-observability-qualification.md)

This report makes no live support claim: it is metadata-only, zero cells are live-qualified, the release has no descriptor record here, Kiro native permission capture is unrun, generic OTLP is a narrow structural receiver contract rather than full payload semantics, and no human, native macOS or productivity claim is made. Synthetic-only materials are never promoted to live support.
