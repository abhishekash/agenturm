# macOS synthetic prompt/label/project fixtures (P-003)

Deterministic, bounded synthetic native sources for all five harnesses:
Codex, Claude Code, Pi, OpenCode and Kiro. No real home directory, secret,
database dump or host-specific absolute path is committed. SQLite databases
(`state_5.sqlite`, OpenCode `opencode.db` in WAL mode) and sidecars are
created at runtime by the factory; this directory only records the golden
expectations in [`expected.json`](expected.json).

## Entry points

- Factory: `crates/applications/agenturm-app/tests/support/macos_fixtures.rs`
  (`FixtureRoot::build`, `providers()`, `write_collection_config`, variants).
  Include it from an integration test with
  `#[path = "support/macos_fixtures.rs"] mod macos_fixtures;`
- Smoke test: `crates/applications/agenturm-app/tests/macos_synthetic_fixtures.rs`
- Golden manifest: `expected.json` in this directory (fixed source, session,
  worker and turn IDs, revisions and timestamps; workspace suffix contains
  spaces and Unicode).

```sh
cargo test --locked -p agenturm-app --test macos_synthetic_fixtures
# run twice (determinism across two temporary roots is asserted in-test):
cargo test --locked -p agenturm-app --test macos_synthetic_fixtures
cargo test --locked -p agenturm-app --test configured_collection
cargo test --locked -p agenturm-app --test sample_extension_composition
```

Collection positives/denials run through the regular configured route
(`agenturm collect --config … --db …` with a pinned adapter catalog) when
`AGENTURM_RUNTIME_PLUGIN_HOST` and the per-provider
`AGENTURM_RUNTIME_<PROVIDER>_ADAPTER` variables are set (as in CI); without
them those cases skip, matching the existing prompt-content tests.

## Expected output per provider

| Provider | Session | Title | Exact user prompt |
| --- | --- | --- | --- |
| Codex | `shared-session-003` | `Codex explicit title` (state DB `name`) | `review the synthetic Codex handoff CODEX_SENTINEL_7f3a` |
| Claude | `shared-session-003` | `Claude explicit title` (custom title beats AI title) | `review the synthetic Claude handoff CLAUDE_SENTINEL_91bc` |
| Pi | `pi-session-003` | `Pi explicit title` (`session_info`) | `review the synthetic Pi handoff PI_SENTINEL_55d0` |
| OpenCode | `ses_003p003` | `OpenCode explicit title` (`session_v2.title`) | `review the synthetic OpenCode handoff OPENCODE_SENTINEL_2e77` |
| Kiro | `sess_003p003` (+ worker `worker-003`) | none (Kiro records no title) | `review the synthetic Kiro handoff KIRO_SENTINEL_8c41` |

`shared-session-003` is deliberately used under both the Codex and Claude
sources (duplicate ID under another source must stay source-scoped). Pi and
OpenCode also carry unnamed sessions with no title. Prompt text never appears
in `query` output; it is only revealed through exact content preview.

## Variants (factory methods, each returns a fresh root)

`variant_missing_source`, `variant_wrong_worker` (Pi `session_info` agent),
`variant_tail_beyond_cursor`, `variant_replaced_db` (OpenCode),
`variant_symlink_source`, `variant_invalid_utf8`,
`variant_same_length_mutation`, `variant_oversized_header` (Codex header over the
1 MiB collection line limit) and `prompts_101` (101 ordered Pi prompts, time tie at indices
50/51). A synthetic registration with the unfamiliar plugin ID
`fixture.macos-synthetic-003` is exercised through the normal app
registration path in the smoke test.

## Teardown

`FixtureRoot` owns its generated root under the system temp directory and
removes only that root on drop. Nothing outside the root is touched; closing
OpenCode WAL/SQLite handles is handled by the factory before return.
