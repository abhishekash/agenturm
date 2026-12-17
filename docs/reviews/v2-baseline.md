# Storage V2 baseline qualification and storage design recommendation (A06)

17 December 2026 · Linux x86_64 verification host · frozen integrated source `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2` · tree `31e4c37fe5183ac722d84c608b8c0ae3bac19c0a` · verified CI release artifacts + synthetic metadata/fixtures only

[Self-contained HTML](v2-baseline.html) · Script: `scripts/storage_v2_baseline.py` · Baseline schema: `agenturm-storage-v2-baseline/1` · Provenance schema: `agenturm-storage-v2-baseline-provenance/1` · Release artifact evidence schema: `agenturm-storage-v2-release-artifact-evidence/1` · Seed: `35035`

> **Recommended target design — eligible for orchestrator design approval; candidate qualification pending:** Sponsor **compact SQLite with in-store Zstd blocks** as the Storage V2 target for C/D design and production-prototype work. Provenance **qualifies** from actual CI release artifacts at `f7e86a31...` (native Darwin/arm64 proof with 33 verifier checks, Linux x86_64 artifact, archive SHA-256s and extracted binary hashes), all seven full A01 families qualify, A05 comparison evidence qualifies with limitations, and baseline A03 parity plus A04 fault CI evidence from successful run `50138436454` at the frozen baseline supports the A06 design decision. The evidence gate is **ready-for-orchestrator-approval** (`eligible_for_approval: true`); A06 never writes Beads and preserves `approved: false`, so the orchestrator can independently verify and record design approval. **Candidate qualification remains pending and unattached** for compact+Zstd A03 parity (C10) and A04 fault (D08) before production acceptance; it is not a blocker to A06 design approval. A05's combined layout remains unmeasured and A01 full workloads were **not** executed on native Apple Silicon release binaries.

## Scope and method

- **Frozen integrated source:** `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2`, tree `31e4c37fe5183ac722d84c608b8c0ae3bac19c0a` (merged main with A01–A05, B01–B02, E01, G01–G02). Both downloaded artifact `source-commit.txt` files and `macos-qualification.txt` `tested_sha` record this SHA; git resolves the same tree. This supersedes the earlier local-only pending provenance record.
- **Actual CI release artifacts verified locally:** Linux x86_64 artifact from workflow run `50138436489` and macOS arm64 candidate artifact from run `50138436832`. Archive SHA-256s, sidecars, extracted binaries and native qualification fields were re-checked with bounded local reads; repository metadata-only report output does not embed private paths.
- **Honest metadata boundaries:** GitHub-hosted runner CPU, RAM, OS release, compiler versions, flags and macOS chip are **not** present in the downloaded artifacts and are recorded as explicit `null` with reasons rather than guessed. The Linux reference host metadata in provenance is collected on the **local Linux x86_64 verification host** and is explicitly labeled `metadata_scope: local-verification-host`, distinct from `ci-release-artifact` workflow/runner proof. The native Apple Silicon record is `metadata_scope: ci-release-artifact`; Linux is never labeled Mac or arm64.
- **No private data or network:** no operator database, provider file, private content, network request, provider-name branch, or Beads write is used. Fixture counts/digests and comparison numbers are bounded synthetic metadata plus repository evidence.
- **Seven frozen A01 families:** all seven full families are qualified with frozen counts and logical SHA-256 digests; smoke variants are CI proxies only and never substitute for the full set for final approval. The runner uses the deterministic A01 expected projection in Python (streaming, constant memory). **No claim is made that A01 full workloads were run on native Apple Silicon or Linux release binaries**; binary archive execution remains explicit follow-up evidence.
- **No cherry-picking:** all seven families remain required; a missing family, duplicate, malformed digest, wrong seed, changed count, or a smoke `fixture_set` cannot pass the final gate.
- **A05 citation with provenance and limits:** one bounded fresh-process sample per operation on `standard-smoke`, one Linux x86_64 host. Timings are not used to rank engines, and no new measurements are invented.

## Frozen CI release artifact evidence

| Item | Linux x86_64 artifact | macOS arm64 candidate artifact |
| --- | --- | --- |
| Workflow run | `50138436489` · `https://github.com/abhishekash/agenturm/actions/runs/50138436489` | `50138436832` · `https://github.com/abhishekash/agenturm/actions/runs/50138436832` |
| Runner / job URL | workflow run URL above | `https://github.com/abhishekash/agenturm/actions/runs/50138436832/job/candidate` |
| Artifact name | `agenturm-rust-linux-x86_64` | `agenturm-rust-macos-aarch64-candidate` |
| Archive name | `agenturm-0.3.30-linux-x86_64.tar.gz` | `agenturm-0.3.30-macos-aarch64.tar.gz` |
| Archive bytes | `19171496` | `11261161` |
| Archive SHA-256 | `6a21e0184bf1bd5d73e20f93b63261a4bea29312bc55241cff0e394f34bfc95d` | `5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc` |
| Sidecar verification | `sha256sum -c agenturm-0.3.30-linux-x86_64.tar.gz.sha256` → OK; SHA-256 and filename match archive | `sha256sum -c agenturm-0.3.30-macos-aarch64.tar.gz.sha256` → OK; SHA-256 and filename match archive |
| Source commit proof | `source-commit.txt` = `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2` | `source-commit.txt` = `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2`; `tested_sha` matches |
| Version | `0.3.30` (archive filename) | `agenturm 0.3.30` (`macos-qualification.txt` and `release-metadata.json`) |
| Release metadata | `release-metadata.json` absent; schema version `null` with reason recorded | `release-metadata.json` schema version `1`: target `aarch64-apple-darwin`, architectures `["arm64"]`, minimum macOS `13.0`, distribution `direct-github-release`, signature `unsigned`, notarization `none`, integrity `HTTPS download plus SHA-256 sidecar`, collection mode `foreground-cockpit` |
| Extracted binaries | 9 `bin/*` regular files hashed and matched recorded hashes | 7 `bin/*` regular files hashed and matched recorded hashes |
| Live verification | `live_verified: true`; source commit, archive sidecar/hash/bytes, all extracted binaries matched | `live_verified: true`; source commit, archive sidecar/hash/bytes, extracted binaries, release metadata, qualification fields and both verifier logs matched |

`macos-qualification.txt` native proof fields recorded verbatim:

| Field | Recorded value |
| --- | --- |
| `version` | `agenturm 0.3.30` |
| `archive_name` | `agenturm-0.3.30-macos-aarch64.tar.gz` |
| `archive_sha256` | `5a8551a4cbcff065dc891327e16ea89f3941b92d7e4cd1926ff03745e0c55efc` |
| `verifier_checks` | `33` |
| `platform` | `Darwin` |
| `architecture` | `arm64` |
| `tested_sha` | `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2` |
| `runner_url` | `https://github.com/abhishekash/agenturm/actions/runs/50138436832/job/candidate` |
| `explicit_entry_path` | `passed` |
| `live_entry_path` | `passed` |
| `doctor_capabilities` | `prompt_history,native_names` |
| `pagination_101` | `passed` |
| `local_calendar_boundary` | `passed` |
| `source_mutation_refusal` | `passed` |
| `private_sentinel_absence` | `passed` |
| `private_operation_denial` | `passed` |

Verifier logs confirmed `agenturm-0.3.30-macos-aarch64.tar.gz: OK`, the archive SHA-256, the native Apple Silicon candidate summary, and `33 checks`; the install verifier log confirmed archive SHA-256 OK and repeated direct-download install/launch/uninstall with retained configuration/history.

### Extracted release binary SHA-256s

Required fixture/host binaries are listed first per platform; all extracted `bin/*` members were hashed.

| Platform | Path | Bytes | SHA-256 |
| --- | --- | ---: | --- |
| Linux x86_64 | `bin/agenturm` | 28,106,968 | `1aa25f6b458d5280e09872f25caa321eb26b5d6e71d85f8b0e1ca9b9006d679b` |
| Linux x86_64 | `bin/agenturm-plugin-host` | 891,072 | `c95fbb61f7c2999e19e8d9e91eee9d299e618a5276a687cbf48d2a3884260d4f` |
| macOS arm64 | `bin/agenturm` | 22,255,936 | `8c5d7a6b46e9a3107b13710cc773232167d988b7a8533b8bd8701f090176a20c` |
| macOS arm64 | `bin/agenturm-plugin-host` | 804,112 | `7761b28ccab023484465ca1f282e6a536657c7f65f763b3254a3b14f43f59fca` |
| Linux x86_64 | `bin/agenturm-claude-harness` | 1,098,712 | `71f48b09d2d8194559a00741315bf6e6e0d464d1e9a8c53b866c0dbb47d9f88f` |
| Linux x86_64 | `bin/agenturm-codex-harness` | 1,279,248 | `8c1671f61c8ea0f98b030c764015af211c0ba4bc37d72fd580f2bf241398cd99` |
| Linux x86_64 | `bin/agenturm-connector` | 5,326,472 | `b105e783052790dd0170b555b4502cc73d3d5ac67997a8394881fdd75418437a` |
| Linux x86_64 | `bin/agenturm-kiro-harness` | 996,304 | `d06bd02f067e6084b76e23d860def30d023b70eeb35615fc1e8dbfdf26a0725c` |
| Linux x86_64 | `bin/agenturm-opencode-harness` | 3,215,464 | `6a0d947cc325ae172ed3a508c6ca2094ce9a2f7eea64d5e15f33fbdbf476dab2` |
| Linux x86_64 | `bin/agenturm-pi-harness` | 1,338,144 | `10ae5986cffbec613c4fb0b804d086ffc1c8824aba16cc676f679e004459c10e` |
| Linux x86_64 | `bin/agenturm-storage-service` | 10,543,104 | `b6f940d8fb3a41058c932aa894d07ff8f78e34d6638b5c2cc5c5ab50ba436ef0` |
| macOS arm64 | `bin/agenturm-claude-harness` | 979,600 | `0411a25e00c2a264efe3708d3472cf8a8bcbd0526de5a34414f5073e221dfa6c` |
| macOS arm64 | `bin/agenturm-codex-harness` | 1,120,880 | `3d6f5d7871b8a9ab09ff0ca03bfa71b3d655cb76fd36f238f44964ee3f42b91e` |
| macOS arm64 | `bin/agenturm-kiro-harness` | 879,568 | `c64da385fe36b37d8fec8ee7ce08f15a3d200935b9ffb498d4558e61cffc0f70` |
| macOS arm64 | `bin/agenturm-opencode-harness` | 2,832,048 | `9dfa7d2090cfebecf59ac0330e5d4e0c1188f5dfd461bf2480cb21387aed6d33` |
| macOS arm64 | `bin/agenturm-pi-harness` | 1,161,200 | `81b94bbaf658b2e9e69d80216d3621c2c9af6a8f27c64a853371f4f5eb0e0075` |

## Provenance and qualification

Provenance schema `agenturm-storage-v2-baseline-provenance/1` / version `1`, seed `35035`, generated at `2026-12-17T20:11:12Z`; live artifact verification completed at `2026-12-17T20:11:14Z` with `verification_status: live-verified`.

| Field | Recorded value | Qualification |
| --- | --- | --- |
| Source SHA / tree | `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2` / `31e4c37fe5183ac722d84c608b8c0ae3bac19c0a` | matches frozen integrated base; source-commit proofs match |
| Platform role(s) | `linux-reference`, `native-apple-silicon` | distinct; Linux is not Mac |
| Linux local verification host | Linux `7.0.0-44-generic`, `x86_64`, Intel i7-1165G7 @ 2.80GHz, RAM `16449536000` B, rustc/cargo `1.100.0`, profile `release` / `--locked`, target `x86_64-unknown-linux-gnu`, Python `3.12.3` / SQLite `3.45.1` | `metadata_scope: local-verification-host`; complete local host reference metadata |
| GitHub Linux runner metadata | OS Linux / `x86_64` target; CPU `null` (runner CPU not in artifact), RAM `null` (runner RAM not in artifact), OS release `null`, compiler/flags `null` with reasons | `metadata_scope: ci-release-artifact`; null + reason, never guessed |
| Native Apple Silicon artifact platform | OS `Darwin`, arch `arm64`; OS release `null`, CPU/RAM `null`, compiler/flags `null` with reasons; chip `null` with reason (not in qualification file/artifact) | `metadata_scope: ci-release-artifact`; native Darwin/arm64 proof present |
| Native Apple Silicon proof | `source_sha` matches `f7e86a31...`; `os_system=Darwin`; `arch=arm64`; `verifier_checks=33`; `tested_sha` matches; runner URL and qualification fields recorded; `collected_at=2026-12-17T20:11:12Z` | `proven: true`, `distinct_from_linux: true` |
| Binary hashes | Both platforms' extracted `agenturm` and `agenturm-plugin-host` SHA-256s present and live-verified | present |
| Provenance status | `qualified` (`qualified: true`) | **qualified from verified CI release artifacts** |

What remains unknown and is explicitly not fabricated: GitHub-hosted Linux runner CPU/RAM/OS release/compiler/flags, and macOS runner OS release/CPU/RAM/chip/compiler/flags are absent from the downloaded artifacts; provenance records explicit `null` values with reasons. Local Linux host metadata describes the verification machine, not the GitHub Linux runner.

## Frozen A01 fixture workloads, counts and digests

All seven full A01 families are frozen before optimization. The logical SHA-256 is the A01 canonical digest over retained facts for each owner, matching the A01 `verify()` digest format; the bounded CI smoke set is studied separately and never replaces these denominators.

| Family | Mode | Producer records | Retained observations | Distinct scoped events | Corrections | Sessions | Key profile counts | Logical SHA-256 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `tiny` | `usage` | 1,000 | 1,000 | 998 | 2 | 10 | `by_kind`: `usage: 1000`; 2 sources | `6e4e00c08e2ec32788b8a605dc8f1cb2f804389ec399f8bd636c9a351f874ea2` |
| `standard` | `usage` | 20,000 | 20,000 | 19,924 | 76 | 200 | `by_kind`: `usage: 20000`; 2 sources | `6dff434cc11573f83ac8b471ac42819eb0ce3b147f250eba45a96b6703be29e5` |
| `large` | `usage` | 1,000,000 | 1,000,000 | 996,110 | 3,890 | 2,000 | `by_kind`: `usage: 1000000`; 2 sources | `0efa9ed8eae8981395fd1b69ac00cb0817614c679667a9a817940a46da4d29a2` |
| `tool-heavy` | `tool-heavy` | 20,000 | 20,000 | 20,000 | 0 | 200 | `by_kind`: `tool: 20000`; `tool_turns: 10000` | `dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37` |
| `telemetry-heavy` | `telemetry-heavy` | 100,000 | 150,000 | 150,000 | 0 | 200 | `by_kind`: `metric_point: 50000`, `trace_span: 50000`, `trace_span_summary: 50000` | `84227835e1f6ac5db3ab0053f0b406da82816abe45e458b1ebb96cba0bce9b7c` |
| `payload-heavy` | `payload-heavy` | 4,000 | 8,000 | 8,000 | 0 | 200 | `by_kind`: `trace_span: 4000`, `trace_span_summary: 4000`; `payload_items: 2000`, `payload_rows: 4000`, `payload_bytes: 16384000` | `fa30a2e16b36c8df635115907da2e693de503fe5354dfb3c5e30fc3121dc45ae` |
| `long-id` | `long-id` | 20,000 | 20,000 | 20,000 | 0 | 200 | `by_kind`: `usage: 20000`; long event IDs 255 B, session IDs 511 B | `98612220c8564644da558516ed0f2ed7ae3fed9d60622d7c673133311d20e19e` |

Coverage metadata retained for the same seven frozen families:

| Family | Shared session IDs | Scoped workers | Adjacent timestamp ties | Long event ID bytes | Long session ID bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| `tiny` | 5 | 30 | 750 | `null` | `null` |
| `standard` | 100 | 150 | 15,000 | `null` | `null` |
| `large` | 1,000 | 1,500 | 750,000 | `null` | `null` |
| `tool-heavy` | 100 | 150 | 17,500 | `null` | `null` |
| `telemetry-heavy` | 100 | 0 | 87,500 | `null` | `null` |
| `payload-heavy` | 100 | 0 | 7,000 | `null` | `null` |
| `long-id` | 100 | 150 | 15,000 | 255 | 511 |

Fixture qualification result: `qualified` for `fixture_set: full` — 7 of 7 required families passed, zero missing families, zero mismatches. The exercise method is `a01-expected-projection`, `archive_generated: false`, `private_content: false`; **binary archive execution with release binaries was not performed**, including on native Apple Silicon, and is not claimed.

## Linked evidence

| Stage | Commit | Evidence paths (SHA-256 in script/report metadata) | Tests / status | Limitation for this A06 gate |
| --- | --- | --- | --- | --- |
| A01 | `ded7f71c47e08e75f7f53c6e517435bd3702c8b9` | `scripts/storage_v2_fixtures.py`, `scripts/storage_v2/{expected,source,workspace}.py` | `v2_a01_repeat`, `v2_a01_scope`, `v2_a01_safety`, `v2_a01_counts` | Deterministic fixture definitions and expected projection linked; full binary archive run on release binaries pending |
| A03 | `5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f` | `crates/storage/agenturm-store/tests/v2_equivalence.rs`, `v2_equivalence/fixture.rs`, `v2_equivalence/oracle.rs` | `v2_a03_identical...`, `v2_a03_negative...`, `v2_a03_scope...`, `v2_a03_revision...`, `v2_a03_unknown...`; CI run `50138436454` success at head `f7e86a31...` | Passing baseline SQLite CI evidence supports A06 design decision; candidate compact+Zstd parity result is not attached and is deferred to C10 qualification |
| A04 | `d37a25a55f95f6a690753a808600736767118858` | `crates/storage/agenturm-store/src/v2_fault_tests.rs`, `lib.rs` | `v2_a04_precommit...`, `v2_a04_postcommit...`, `v2_a04_failed_commit...`, `v2_a04_full...`, `v2_a04_reader...`, `v2_a04_lease...`, `v2_a04_maintenance...`; CI run `50138436454` success at head `f7e86a31...` | Passing baseline SQLite CI evidence supports A06 design decision; candidate compact+Zstd fault result is not attached and is deferred to D08 qualification |
| A05 | `e9104354ddc5c126b137efe87885271733107515` | `docs/reviews/v2-engine-comparison.{md,html}`, `scripts/storage_v2_compare.py` (`514d2a9191c9d998286e6b47a3bdfd25fa0908fb56ea1b587fd6176eb71cb5d1`) | Synthetic engine/layout comparison `standard-smoke`, seed `35035`; report base `5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f` | Reference study only: one Linux host, single fresh-process samples, separate compact and Zstd prototypes, no production wiring or cross-platform proof |

## A05 comparison and compact/archived targets vs measured baseline

The A05 comparison used one equivalent synthetic fixture for every engine: `standard-smoke`, seed `35035`, 520 retained observations, 10 batches, fixture digest `c0d986708fce4d76e1c597d6a8576899c03ad4665cdf6a75207e6d6c57c3b3cf`, logical digest `50957a9d109fcb83f4669b021267dc02437fc18d815611caf735b7c3ebfe8f33`, page-order digest `2ccefd5cd26b620d20576e4e7ebf4ad6ae2adc6005b20cced5403a884acd32d3`. All SQLite layouts were counted once recursively, including indexes, WAL/SHM/journal, known sidecars, replay/receipt tables, locators and compressed blocks; SQLite `dbstat` is a subset of main-file bytes and is never added twice.

| Engine / target | Status / classification | Counted layout bytes | Main bytes | WAL bytes | SHM bytes | vs measured baseline |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| `sqlite-current` (measured baseline) | equivalent; production-ready | 446,464 | 413,696 | 0 | 32,768 | baseline |
| `sqlite-compact` (compact target, measured separately) | exploratory prototype; all 6 parity checks true | 344,064 | 311,296 | 0 | 32,768 | −102,400 B (−22.9%) |
| `sqlite-zstd-blocks` (archived-block target, measured separately) | exploratory prototype; all 6 parity checks true | 225,280 | 192,512 | 0 | 32,768 | −221,184 B (−49.5%) |
| combined compact + in-store Zstd | proposed target | **not measured** | — | — | — | no A05 measurement; prototype only |
| `duckdb-parquet` (default) | unsupported (module absent); null, never zero | `null` | `null` | `null` | `null` | excluded |
| `duckdb-parquet` (optional 2.0.1 exploratory) | non-equivalent (`concurrent_reader` false); excluded | 45,033 | 43,171 Parquet | 0 | 0 | −89.9% but not equivalent |
| `redb` | unsupported; null, never zero | `null` | `null` | `null` | `null` | excluded/unmeasured |
| Dolt | separate task-memory assessment; not benchmarked | `null` | `null` | `null` | `null` | no comparison measurement |

SQLite `dbstat` attribution (subset of already-counted main bytes; not added a second time):

| Engine | Tables | Indexes | Compressed blocks | Locators | Replay | Auxiliary | Other | Sum = main |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `sqlite-current` | 184,320 | 188,416 | 0 | 0 | 16,384 | 24,576 | 0 | 413,696 |
| `sqlite-compact` | 135,168 | 122,880 | 0 | 0 | 16,384 | 36,864 | 0 | 311,296 |
| `sqlite-zstd-blocks` | 16,384 | 28,672 | 36,864 | 69,632 | 16,384 | 24,576 | 0 | 192,512 |

Raw A05 single-run fresh-process timings (milliseconds, including interpreter startup; informational only, **not** used to rank engines because repeat runs differed materially):

| Engine | Ingest | Random lookup | Page order | Concurrent reader | Backup | Maintenance |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `sqlite-current` | 416.682 | 229.345 | 237.273 | 264.057 | 279.232 | 289.944 |
| `sqlite-compact` | 496.131 | 254.782 | 240.508 | 269.529 | 408.121 | 286.893 |
| `sqlite-zstd-blocks` | 1393.707 | 238.703 | 236.245 | 240.187 | 265.207 | 290.538 |

Honest comparison boundary: A05 demonstrates equivalent synthetic parity and byte headroom for two **separate** prototypes on one fixture and one Linux host. It does not measure the combined compact+Zstd layout, production migration/crash behavior, retention soak, native Apple Silicon behavior, or repeated timing distributions.

## Baseline CI evidence and candidate qualification split

A06 is the design-approval gate that precedes and unblocks C/D. It therefore requires passing **baseline SQLite** A03/A04 evidence with frozen-SHA CI provenance, while candidate compact+Zstd A03/A04 qualification is tracked separately for production acceptance in C10/D08.

- **CI baseline run:** `CI` run `50138436454` at `https://github.com/abhishekash/agenturm/actions/runs/50138436454`, head `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2`, conclusion `success`; job `Rust protocol and plugin adapters` (`https://github.com/abhishekash/agenturm/actions/runs/50138436454/job/154604177448`) conclusion `success`. Workflow `.github/workflows/ci.yml` SHA-256 `f81a3c3e1d3c70f22c4d34802a0b16988647b665cfb92f999f6d4315a1495b1c` records `cargo test --workspace --locked`. Run metadata was verified read-only with `gh run view 50138436454 --json headSha,conclusion,url,name,jobs`.
- **Baseline A03 parity evidence** (schema `agenturm-storage-v2-baseline-ci-evidence/1`, kind `a03-baseline-parity`): commit `5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f`, linked paths/tests/file hashes as above, frozen `source_sha` match, `result_present: true`, `passed: true`, CI run `50138436454` result recorded, `candidate_result_claimed: false`. Scope: `baseline-sqlite` — “Baseline SQLite at frozen f7e86a31; candidate compact+Zstd parity deferred to C10 qualification”.
- **Baseline A04 fault evidence** (schema `agenturm-storage-v2-baseline-ci-evidence/1`, kind `a04-baseline-fault`): commit `d37a25a55f95f6a690753a808600736767118858`, linked paths/tests/file hashes, frozen `source_sha` match, `result_present: true`, `passed: true`, same successful CI run result, `candidate_result_claimed: false`. Scope: `baseline-sqlite` — “Baseline SQLite at frozen f7e86a31; candidate compact+Zstd fault evidence deferred to D08 qualification”.
- **Candidate qualification** (schema `agenturm-storage-v2-candidate-qualification/1`): `status: pending-candidate-qualification`, `result_present: false`, `passed: null`, `blocks_design_approval: false`, `blocks_production_acceptance: true`, `required_for: ["C10", "D08"]`. Candidate compact+Zstd A03 parity (C10) and A04 fault (D08) results are **not attached and not claimed**; they are required before production acceptance, not before A06 design approval. Production acceptance status is `pending-candidate-qualification`, `eligible: false`.

## Recommended storage design and qualification gate status

**Recommendation:** target `sqlite-compact-in-store-zstd-blocks` (compact SQLite reference layout with in-store Zstd observation blocks) for C/D design and production-prototype work. Comparison evidence passes the tightened gate (equivalent fixture, measured compact and archived targets with parity, includes indexes/WAL/auxiliary/replay bytes), records `measured_combined_layout: false`, and does not authorize production behavior changes or weaken existing SQLite parity.

| Gate requirement | Status | Evidence / missing item |
| --- | --- | --- |
| Frozen source SHA/tree | **passed** | `f7e86a31c9bbad4c4c0a2f72062377a50b077ed2` / `31e4c37fe5183ac722d84c608b8c0ae3bac19c0a`; source-commit and tested_sha proofs match |
| Release artifact provenance | **qualified** | Live-verified Linux x86_64 + macOS arm64 archives, sidecars, extracted binary hashes and native proof; `verification_status: live-verified` |
| Native Apple Silicon proof | **qualified** | Darwin/arm64, `source_sha` match, `verifier_checks=33`, runner URL and qualification fields; Linux reference distinct |
| Full seven-family A01 fixture set | **qualified** | `fixture_set=full`, 7/7 families match frozen counts and logical digests; smoke set rejected for final approval |
| A05 comparison evidence | **qualified with limitations** | Equivalent fixture, measured compact/archived targets with parity and exact-once bytes; single Linux host, separate prototypes, combined layout unmeasured |
| Baseline A03 parity evidence | **passed** | 5ed31bbd oracle/tests and CI run `50138436454` success at frozen f7e86a31; scope baseline SQLite, candidate parity deferred to C10 |
| Baseline A04 fault evidence | **passed** | d37a25a5 fault harness/tests and CI run `50138436454` success at frozen f7e86a31; scope baseline SQLite, candidate fault deferred to D08 |
| A06 evidence gate | **ready-for-orchestrator-approval** | `eligible_for_approval: true`, `approved: false`; missing baseline gate items: none; candidate qualification intentionally separate |
| Candidate compact+Zstd qualification | **pending-candidate-qualification** | Candidate A03 parity (C10) and A04 fault (D08) results not attached/not claimed; required for production acceptance, not a blocker to A06 design approval |
| Final Beads design approval | **eligible for orchestrator action — orchestrator-owned** | A06 performs no Beads writes and never auto-approves (`approved: false`); orchestrator verifies and records design approval in Beads; C10/D08 retain candidate production-acceptance obligations |

**Can design approval be granted now?** **Yes — by the orchestrator after independent verification, not by this script.** Provenance, native Apple Silicon proof, release binary hashes, full seven-family fixture qualification, A05 comparison reference and passing baseline A03/A04 CI evidence now satisfy the A06 design-approval gate (`ready-for-orchestrator-approval`, `eligible_for_approval: true`, `approved: false`). The orchestrator can honestly record that the compact SQLite with in-store Zstd target design is **approved as the Storage V2 design to unblock C/D**, explicitly scoped to baseline evidence and exploratory A05 comparison, while **candidate production acceptance remains pending**. C10 must attach candidate-layout A03 parity qualification and D08 must attach candidate-layout A04 fault qualification before production acceptance; the combined layout's footprint/performance also remains unmeasured in A05 and must be measured during C/D validation. If the orchestrator rejects the design, C/D must be explicitly revised or blocked before coding.

## Reproduce and validate

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_v2_a06_*.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_benchmark_macos_cockpit.py' -v
(cd /tmp/opencode/a06-linux-artifact && sha256sum -c agenturm-0.3.30-linux-x86_64.tar.gz.sha256)
(cd /tmp/opencode/a06-mac-artifact && sha256sum -c agenturm-0.3.30-macos-aarch64.tar.gz.sha256)
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_baseline.py \
  --fixture-set smoke --pretty \
  --linux-artifact-dir /tmp/opencode/a06-linux-artifact \
  --macos-artifact-dir /tmp/opencode/a06-mac-artifact \
  --output /tmp/opencode/storage-v2-a06-smoke.json
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_baseline.py \
  --fixture-set full --pretty \
  --linux-artifact-dir /tmp/opencode/a06-linux-artifact \
  --macos-artifact-dir /tmp/opencode/a06-mac-artifact \
  --output /tmp/opencode/storage-v2-a06-full.json
git diff --check
```

The CLI expected qualification tree defaults to the frozen base tree `31e4c37fe5183ac722d84c608b8c0ae3bac19c0a`; an explicit tree override requires `--tree-override-reason`. The gate requires `fixture_set: full`, validates measured/parity comparison targets, and validates passing baseline A03/A04 CI evidence at the frozen SHA with scope `baseline-sqlite`; it always preserves `approved: false`. `--require-qualified` exits 2 only when the gate is not eligible. Candidate qualifier results are separate and reported as pending without claiming them. Named regression tests cover provenance/source-SHA/binary-digest/native-arm64-proof controls (`v2_a06_provenance`), all-seven-family count/digest requirements with favorable-subset and tamper negatives (`v2_a06_fixtures`), gate controls requiring full fixture set, measured/parity comparison targets, missing/failed/malformed baseline A03/A04 CI evidence, candidate-qualification separation and orchestrator ownership (`v2_a06_gate`), and self-contained responsive light/dark report validation (`v2_a06_reports_present_and_self_contained`).

## Artifact verification and candidate evidence handoff

The release artifacts were downloaded from the workflow runs above and verified locally with the commands in Reproduction. Re-running artifact verification is bounded to explicit supplied directories and never accesses the network. If future CI artifacts are rebuilt for a new frozen SHA, run the same script on the integrated base with the new artifact directories; a future native rebuild must keep Darwin/arm64 proof distinct from Linux and record unavailable runner fields as null plus reasons rather than guessing.

The orchestrator may now independently verify the baseline CI result (`CI` run `50138436454` at `f7e86a31...`, conclusion `success`) and record approval of the compact SQLite with in-store Zstd design in Beads to unblock C/D. Candidate compact+Zstd qualification remains deferred: C10 must run and attach the linked A03 equivalence suite against the implemented candidate layout, and D08 must run and attach the linked A04 fault suite against that layout before production acceptance. For example after wiring:

```sh
cargo test --locked -p agenturm-store v2_a03_ -- --nocapture
cargo test --locked -p agenturm-store v2_a04_ -- --nocapture
```

A06 performed no production code changes, no Beads writes, no push, and does not claim those candidate tests ran here.

## Open risks and limitations

- Native Apple Silicon proof is CI workflow/verifier evidence (`macos-qualification.txt`, 33 checks, tested SHA) for the release archive, not a fresh A01 storage workload run on native arm64; runner OS release/CPU/RAM/chip/compiler/flags are absent and recorded as explicit `null` with reasons.
- A01 full workloads were not executed against release binaries on native Apple Silicon or Linux; fixture counts/digests are exact for the deterministic synthetic expected projection, not archive-generation or OS behavior proof. Local Linux host metadata describes this verification machine, not the GitHub-hosted Linux runner.
- Baseline A03/A04 evidence is CI run metadata plus linked committed tests/workflow (`cargo test --workspace --locked` success at frozen f7e86a31), not a fresh A06 local test run or a candidate compact+Zstd run.
- A05 covers only `standard-smoke` on one Linux x86_64 host with single fresh-process samples; repeat-run ingest timings varied materially, and there is no sustained load, retention soak, migration, crash-recovery, or combined-layout measurement.
- Compact SQLite and in-store Zstd blocks were measured separately; the combined design's footprint and performance remain unmeasured hypotheses for C/D.
- Candidate compact+Zstd A03 parity (C10) and A04 fault (D08) results are not attached/not claimed; production acceptance remains pending until they qualify the implemented candidate layout. This is not a blocker to A06 design approval.
- `redb` and Dolt are unsupported/unmeasured (`null`, never zero), and optional DuckDB/Parquet is non-equivalent for transactional concurrent readers.
- Final design approval still belongs to the orchestrator in Beads and is not auto-approved (`approved: false`); A06 does not write Beads or authorize production changes.
