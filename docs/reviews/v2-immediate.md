# Storage V2 immediate-fix qualification on existing histories (B07)

18 December 2026 · Linux x86_64 verification host (`Linux 7.0.0-44-generic`, `rustc 1.100.0`, `cargo 1.100.0`) · base source `c68b4455f7bafc056947cfcfc319f9d456c9926c` · tree `2b24d747a5cbd2bbeeca878b51144bad17497560` · branch `v2/B07` · synthetic temporary histories only

[Self-contained HTML](v2-immediate.html) · Tests: `crates/applications/agenturm-app/tests/storage_v2_immediate.rs`

> **Qualification: Linux-qualified; independently releasable without C/D implementation.** B01–B06 work on existing schema-35 histories with no migration, schema version change, block codec, or C/D dependency. The four named B07 tests pass (`v2_b07_policy`, `v2_b07_preview`, `v2_b07_compact`, `v2_b07_compatibility`), the full `agenturm-app` suite passes (593 passed, 0 failed, 9 ignored), and measured compaction reduced the main file from 884,736 to 417,792 bytes and the compact report total footprint from 1,003,520 to 536,576 bytes (reclaimed 466,944 bytes; free pages 112 → 0). Native macOS execution of the B stack was **not** run here; mac/Linux evidence is kept distinct below. Three integration boundaries remain explicit and must not be misread as C/D blockers: B05 bounded maintenance is wired into the collector writer tick behind the explicit `AGENTURM_BOUNDED_RETENTION_MAINTENANCE=1` opt-in (one bounded batch per scheduling opportunity, skipped under failure or pending-index pressure) and both local and broker `retention run` paths use the bounded maintenance batch; automatic deletion remains default-off pending F01 eligibility; B02 profiles are contracts/preview metadata without a write-activation command; and retention maintenance now consults saved-task/pending-request anchors and E07 pinned evidence (skipping when protected and failing closed when unresolved), while the preview-to-removal equality fixture still keeps protected rows recent and does not claim F01 qualification.

## Scope and method

- **Frozen base:** `c68b4455f7bafc056947cfcfc319f9d456c9926c` (B06 integrated on `main`), tree `2b24d747a5cbd2bbeeca878b51144bad17497560`, checked out on branch `v2/B07`. B07 adds only the named integration test target and this review report; no production code, manifest, `Cargo.lock`, schema, provider branch, or shared wiring was edited.
- **Isolation:** every test builds temporary synthetic homes and histories under `/tmp/opencode` (or the system temporary directory when `/tmp/opencode` is absent) and removes them on drop. Native provider inputs are the deterministic synthetic five-provider fixture in `tests/support/macos_fixtures.rs` (Codex, Claude, Pi, OpenCode SQLite/WAL, Kiro) under its own temporary root; all raw file SHA-256 hashes are compared byte-for-byte before and after storage operations.
- **Fixed evaluation:** preview tests pin evaluation time `eval` and policy age 7 days, giving cutoff `eval - 7d`; strict older-than-cutoff eligibility keeps a record exactly at cutoff. The compact test runs bounded maintenance at the same pinned time before offline compaction.
- **Native boundary:** Linux x86_64 executed all commands in this report. No native macOS B-stack test or binary execution was performed. The local arm64 release artifact is a prior 0.3.30 artifact that predates B01–B06 and cannot execute on Linux x86_64; its verified provenance is recorded as prior-release context only, never as B-stack macOS qualification.
- **No operator/private data:** no operator database, provider file, credential, or network request was used. Artifact checks used read-only local copies.

## Named tests and evidence

| Case | What ran | Result / evidence |
| --- | --- | --- |
| `v2_b07_policy` | CLI `retention set --max-age-days 30`, two separate managed `agenturm collect` restarts, read-only reopen, `retention run`, invalid-option refusal, then a separate fixture with explicit `retention disable` across two more managed restarts | Explicit 30-day policy remained `2592000000000000` ns after both restarts; `retention run` removed 1 old row, retained the recent row and cursor. Invalid `--max-age-days 0` was rejected without changing policy. Explicit disable stayed `{"max_age_ns": null}` with cutoff 0 across two restarts; `retention run` returned `null` and preserved old/recent rows. Provider fixture hashes unchanged. |
| `v2_b07_preview` | Fixed 12-row synthetic fixture (6 strictly old, 1 exactly at cutoff, 3 recent, 1 saved-task-anchored recent, 1 pending-request recent), Balanced profile metadata, explicit 7-day automatic policy, pinned evaluation, CLI status/cleanup preview, then B05 maintenance at the same pinned time; separately a legacy unmanaged fixture | Preview: 12 scanned, 6 eligible, 2 protected, 4 retained; `physical_savings_bytes` null; replay estimate 6 retired identities. CLI status/preview read-only and caller files unchanged; temp directory clean. B05 maintenance removed exactly 6 observations in 1 batch (matching preview eligible count), advanced cutoff to `eval - 7d`, retired 6 identities, left exactly the 6 retained rows, and re-preview reported eligible 0. Legacy negative control: preview eligible 0/retained 2 and maintenance idle (removed 0). Provider hashes unchanged. |
| `v2_b07_compact` | 1,200 old + 10 recent synthetic observations, Balanced profile metadata and explicit 7-day policy, B05 maintenance, CLI status/dry-run/compact, active-writer negative control, and public-query comparison | Maintenance removed 1,200 observations in 3 batches (≤500 each). Before compaction: main 884,736 B, compact report total 1,003,520 B, free pages 112. Dry-run produced no mutation and projected reduction. Active writer was refused with exit code 2 and no caller mutation. Compact exited 0 with integrity and logical-equivalence verified: main 417,792 B, compact report total 536,576 B, reclaimed 466,944 B, free pages 0, mode 0600, no staging remnants. Retention state, cursor, history identity, 11 retained observations (10 retained plus the post-busy synthetic row), saved task, and bounded public queries matched before/after. Provider hashes unchanged. |
| `v2_b07_compatibility` | Legacy unmanaged history in a read-only directory (files 0444, directory 0555, rollback journal mode), direct `Store::open_read_only`, CLI status/preview, unchanged directory/entries hashes; separate legacy unmarked-age fixture with an established cutoff | Read-only history opened with integrity check, CLI status `legacy_unmanaged`/`managed: false`, preview eligible 0/retained 2/physical savings null, and byte-identical directory entries and hashes (no new lock or sidecars). Native synthetic provider inputs were byte-identical before/after (all five fixture providers). Legacy unmarked 10 ns age policy was disabled by managed startup (`policy.max_age_ns = null`) without rollout, cutoff stayed 20; `retention run` returned `null` and removed nothing; setting a longer 100 ns policy and applying at clock 31 did not lower cutoff below 20. |

## Measured allocation / logical vs physical results

Pinned compact fixture metrics (`v2_b07_compact` stdout, bytes):

| Metric | Before compaction | After compaction | Delta |
| --- | ---: | ---: | ---: |
| Main database file | 884,736 | 417,792 | −466,944 |
| Compact report total footprint (main + WAL/SHM/sidecars) | 1,003,520 | 536,576 | −466,944 |
| SQLite free pages (status) | 112 | 0 | −112 |
| Logical observations | 11 retained after maintenance and busy control | 11 retained after compaction | 1,200 removed by bounded maintenance; compaction preserves all 11 |
| Reclaimed bytes reported by compact | — | 466,944 | — |

Logical removal and physical reclamation stay distinct: the preview reports logical counts/estimates and `physical_savings_bytes: null`; compaction measures raw file bytes before/after and reports the 466,944-byte physical reduction. Compaction is not secure erasure.

## Prior release comparison on equivalent synthetic histories

Prior public 0.3.30 release artifact read locally (read-only): `agenturm-0.3.30-linux-x86_64.tar.gz`, 19,170,555 bytes, SHA-256 `ffe00b442444712b7cb31442f8f524c9995b344fbf47383fe6ee13a8d33fff09`, sidecar check OK; source commit `979e7ef312561542b9523052ffc7c28a1e6a6ca7` (tag `rust-v0.3.30`); extracted Linux binary SHA-256 `58a4cf506e10aa4b3279c6dd4ff5b6e19cb20fc3be5550feb89adbf31a8589f6`. Two identical schema-35 copies of a synthetic history carrying an explicit 30-day policy were each run through the same managed `agenturm collect` config:

| Check | Prior 0.3.30 Linux binary | Integrated candidate |
| --- | --- | --- |
| `retention status` after managed `collect` | `policy.max_age_ns: null`, `cutoff_unix_ns: 0` (explicit age lost — red baseline) | `policy.max_age_ns: 2592000000000000`, `cutoff_unix_ns: 0` (explicit age preserved — green) |
| `retention status` on candidate-created history (cross-open) | exit 0, reads same 30-day policy; candidate DB SHA-256 unchanged | exit 0, same 30-day policy |
| `retention status` on prior-created history | exit 0, null policy | exit 0, null policy |
| `storage status --db ... --json` | exit 2, usage text (command absent) | exit 0, schema `agenturm-storage-v2-status/1`, status `ok`, user_version 35 |

Prior release macOS evidence (read-only, local): `agenturm-0.3.30-macos-aarch64.tar.gz`, 11,244,076 bytes, SHA-256 `d52db233e22c0c93c922c776140f812301ce3b85255ea7e7b27ade0541e535e4`, sidecar check OK; `macos-qualification.txt` records Darwin/arm64, `tested_sha=979e7ef312561542b9523052ffc7c28a1e6a6ca7`, 33 verifier checks. This artifact **cannot** be executed on the Linux host, predates B01–B06, and is **not** counted as B-stack macOS qualification. Required macOS evidence: run `cargo test --locked -p agenturm-app v2_b07_ -- --nocapture` and `cargo test --locked -p agenturm-app` on a genuine Darwin/arm64 runner (and a native candidate artifact build for release qualification) before claiming Mac results.

## Validation commands and counts

All commands ran from `/tmp/opencode/agenturm-v2-B07` with `CARGO_TARGET_DIR=/tmp/opencode/agenturm-v2-target-B07` and `CARGO_BUILD_JOBS=1`:

| Command | Passed | Failed | Ignored | Result |
| --- | ---: | ---: | ---: | --- |
| `cargo test --locked -p agenturm-app v2_b07_ -- --nocapture` | 4 | 0 | 0 | passed (4 matched B07 tests; compact metrics printed) |
| `cargo test --locked -p agenturm-app` | 593 | 0 | 9 | passed |
| `cargo test --locked -p agenturm-store v2_b0 -- --nocapture` | 26 | 0 | 0 | passed (existing B01/B02/B05/B06 store suites) |
| `cargo fmt --all -- --check` | — | — | — | exit 0 |
| `git diff --check` | — | — | — | exit 0 |
| `cargo clippy --locked -p agenturm-app --all-targets -- -D warnings` | — | — | — | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | — | — | — | exit 0 |

The focused run's `--nocapture` metrics line was:

```
v2_b07_compact metrics: removed_observations=1200 maintenance_batches=3 before_main_bytes=884736 after_main_bytes=417792 reclaimed_bytes=466944 before_total_bytes=1003520 after_total_bytes=536576 status_raw_before=970752 status_raw_after=536576 free_pages_before=112 free_pages_after=0 retained_observations=11
```

`v2_b07_` validation also exercises positive and deliberate negative controls: invalid retention input, legacy unmarked policy disabled without activation or cutoff rollback, legacy unmanaged preview no-op, active-writer compact refusal with byte-identical caller files, and read-only legacy directory/entries unchanged. B07 made no production behavior change, so the prior 0.3.30 managed-restart result above is the red-to-green evidence for the B01 persistence fix; B03–B06 controls are absent from that prior release and are qualified green on the integrated candidate.

## Qualification and open boundaries

- **Independently releasable without C/D implementation:** **qualified for existing-schema B01–B06 storage fixes on Linux x86_64.** Existing histories (schema 35, legacy unmanaged metadata, read-only rollback-journal copy) open and stay byte-identical; explicit retention choices survive managed restarts; status and preview are read-only; preview eligible counts match B05 bounded logical removal on the fixed fixture; B06 offline compaction reclaims measured physical free pages while preserving public queries; synthetic native provider inputs remain byte-identical. No C/D migration, verifier, block format, or new schema version is required.
- **Not yet qualified / integration boundaries:** (1) Native macOS/arm64 execution of B07 and the B stack remains required evidence; this report is Linux-only. (2) B05 bounded maintenance is wired into the app collector writer tick behind the explicit `AGENTURM_BOUNDED_RETENTION_MAINTENANCE=1` opt-in, advancing at most one `MAX_MAINTENANCE_BATCH_RECORDS` batch per scheduling opportunity and skipping while catalog/index backfill or failures are pending; `retention run` local and broker paths also advance one bounded batch, and unresolved protection fails closed. Automatic deletion remains default-off and opt-in pending F01 eligibility verification. (3) B02 profile metadata is consumed by status/preview but has no profile-selection activation command; preview uses it without mutating history. (4) Cleanup preview reports saved-task/unresolved protection, and bounded retention maintenance now checks saved tasks, pending request references, and E07 pinned evidence before a batch; protected evidence is skipped conservatively and unresolved protection fails closed. F01 qualification is still required before enabling automatic deletion by default. The equality fixture keeps protected rows recent and does not claim old protected rows are preserved under every production configuration.
- **Scope boundary:** No release publication, tag, push, PR/merge, Beads write, or operator-state migration was performed by B07.
