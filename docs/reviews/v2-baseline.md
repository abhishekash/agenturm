# Storage V2 baseline qualification and storage design recommendation (A06)

17 December 2026 · Linux x86_64 qualification run · frozen integrated source `4898aa107708ccbde590e810ddee3940c84861fa` · tree `3922e8a788232672cc55d3c328178d76c39d4863` · synthetic metadata and fixtures only

[Self-contained HTML](v2-baseline.html) · Script: `scripts/storage_v2_baseline.py` · Baseline schema: `agenturm-storage-v2-baseline/1` · Provenance schema: `agenturm-storage-v2-baseline-provenance/1` · Seed: `35035`

> **Recommended target design — qualification pending:** Sponsor **compact SQLite with in-store Zstd blocks** as the Storage V2 target for C/D prototyping, based on A05's equivalent-synthetic-fixture parity and exact-once byte headroom. This is **not** a production approval: the A06 qualification gate is **pending** because native Apple Silicon (Darwin/arm64) provenance and proof, frozen-source release binary hashes, candidate A03 parity results and candidate A04 fault results are missing. A05 measured compact SQLite and SQLite+Zstd blocks **separately**; the combined compact+in-store-Zstd layout has no direct measurement. Final Beads design approval is **orchestrator-owned and pending**; A06 does not write Beads.

## Scope and method

- **Frozen source:** one integrated prerequisite base, `4898aa107708ccbde590e810ddee3940c84861fa` with tree `3922e8a788232672cc55d3c328178d76c39d4863`. The baseline record includes schema/version, generated-at timestamp, seed `35035`, platform role, OS, architecture, CPU, RAM, compiler versions, build flags and binary-hash slots (empty and explicitly missing here, never fabricated).
- **Metadata only:** no operator database, provider file, private content, network request, provider-name branch, or Beads write is used. All fixture counts, digests and comparison numbers are bounded metadata from synthetic workloads and linked repository evidence.
- **Seven frozen A01 families:** all seven full A01 families are named and qualified together with frozen counts and logical SHA-256 digests; smoke variants are CI proxies only and are not substituted for the full denominators. The runner exercises the deterministic A01 expected projection in Python (streaming, constant memory) without requiring a Rust build. Native/archive binary fixture execution remains an explicit follow-up for a runner that has release binaries built from the frozen SHA.
- **No cherry-picking:** every family from A01 remains in the required set; a missing family, duplicate, malformed digest, wrong seed or changed count fails qualification.
- **A05 is cited with provenance and limits:** its measurements are one bounded fresh-process sample per operation on `standard-smoke` on one Linux x86_64 host. Timings are not used to rank engines, and no new measurements are invented here.

## Provenance and qualification

Local qualification record captured by `scripts/storage_v2_baseline.py` on this Linux runner:

| Field | Recorded value | Qualification |
| --- | --- | --- |
| Schema / version | `agenturm-storage-v2-baseline-provenance/1` / `1` | present |
| Generated at | `2026-12-17T19:37:15Z` | present (UTC) |
| Seed | `35035` | present |
| Source SHA / tree | `4898aa107708ccbde590e810ddee3940c84861fa` / `3922e8a788232672cc55d3c328178d76c39d4863` | matches frozen integrated base |
| Platform role | `linux-reference` | distinct from native Apple Silicon; Linux is never labeled Mac |
| OS | Linux `7.0.0-44-generic` | present |
| Architecture | `x86_64` | present; not arm64 |
| CPU | 11th Gen Intel(R) Core(TM) i7-1165G7 @ 2.80GHz | present |
| RAM | `16449536000` bytes (16,449,536,000 B) | present |
| Compiler | rustc `1.100.0 (0ef1bc386 2026-11-09)` · cargo `1.100.0 (3acc79c0f 2026-11-05)` | present |
| Build flags | profile `release`; cargo flags `--locked`; rustflags empty; target `x86_64-unknown-linux-gnu`; build command not recorded (`null`) | declared flags present; no release build attached |
| Python / SQLite runtime | Python `3.12.3` / SQLite `3.45.1` | present |
| Binary hashes | `agenturm`, `agenturm-plugin-host`: **missing** (`binaries: []`) | **pending** |
| Native Apple Silicon platform | Darwin/arm64 platform record with chip, CPU, RAM, compiler, flags, binary hashes | **missing** |
| Native Apple Silicon proof | explicit Darwin/arm64 proof with chip, matching source SHA, collected-at and command | **missing** |
| Provenance status | `pending` (`qualified: false`) | **fails qualification honestly** |

Exact provenance evidence still missing:

1. Release binaries built from the frozen source SHA on Linux, with SHA-256 digests and byte sizes for `agenturm` and `agenturm-plugin-host` (`--emit-provenance`/`--binary-dir` collects these without inventing values).
2. A native Apple Silicon platform record: OS `Darwin`, architecture `arm64`, chip, CPU/RAM, compiler/flags and the same two release binary hashes built from the same frozen SHA.
3. A distinct native Apple Silicon proof record whose `source_sha` matches the frozen source, whose `os_system` is `Darwin` and `arch` is `arm64`, with chip, collection timestamp and reproducible command. A Linux record, an `x86_64` record or a Linux-labeled-Mac proof is rejected as invalid; it can never satisfy the native arm64 requirement.
4. Candidate A03 parity results and candidate A04 fault results for the proposed production compact+in-store-Zstd layout (linked test suites exist, but no candidate results are attached).
5. Processor-architecture-contradicting records are rejected rather than normalized; the qualification status remains pending until the missing native/fault/parity evidence is collected.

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

Fixture qualification result: `qualified` — 7 of 7 required families passed, zero missing families, zero mismatches. The exercise method is `a01-expected-projection`, `archive_generated: false`, `private_content: false`; binary archive execution with frozen release binaries is not claimed.

## Linked evidence

| Stage | Commit | Evidence paths (SHA-256 in script/report metadata) | Tests / status | Limitation for this A06 gate |
| --- | --- | --- | --- | --- |
| A01 | `ded7f71c47e08e75f7f53c6e517435bd3702c8b9` | `scripts/storage_v2_fixtures.py`, `scripts/storage_v2/{expected,source,workspace}.py` | `v2_a01_repeat`, `v2_a01_scope`, `v2_a01_safety`, `v2_a01_counts` | Deterministic fixture definitions and expected projection linked; full binary archive run pending |
| A03 | `5ed31bbd0335bfbc0b01a4f6cceb1af3051e815f` | `crates/storage/agenturm-store/tests/v2_equivalence.rs`, `v2_equivalence/fixture.rs`, `v2_equivalence/oracle.rs` | `v2_a03_identical...`, `v2_a03_negative...`, `v2_a03_scope...`, `v2_a03_revision...`, `v2_a03_unknown...` | Tests committed; no candidate parity result attached for a production compact+Zstd layout; A05 prototype parity is exploratory |
| A04 | `d37a25a55f95f6a690753a808600736767118858` | `crates/storage/agenturm-store/src/v2_fault_tests.rs`, `lib.rs` | `v2_a04_precommit...`, `v2_a04_postcommit...`, `v2_a04_failed_commit...`, `v2_a04_full...`, `v2_a04_reader...`, `v2_a04_lease...`, `v2_a04_maintenance...` | Tests committed for the current SQLite baseline; no candidate fault result attached for the proposed layout |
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

## Recommended storage design and qualification gate status

**Recommendation:** target `sqlite-compact-in-store-zstd-blocks` (compact SQLite reference layout with in-store Zstd observation blocks) for C/D design and production-prototype work, conditional on completing the gates below. The recommendation is supported by A05 comparison evidence (`supported_by_comparison_evidence: true`, `status: recommended-target-pending-qualification`), explicitly records `measured_combined_layout: false`, and does not authorize production behavior changes or weaken existing SQLite parity.

| Gate requirement | Status | Evidence / missing item |
| --- | --- | --- |
| Frozen source SHA/tree | present | `4898aa107708ccbde590e810ddee3940c84861fa` / `3922e8a788232672cc55d3c328178d76c39d4863` |
| Linux reference platform record | present but incomplete | OS/arch/CPU/RAM/compiler/flags recorded; release binary hashes missing for `agenturm` and `agenturm-plugin-host` |
| Native Apple Silicon proof | **pending** | Darwin/arm64 platform record and explicit `native_apple_silicon_proof` are missing; Linux is not Mac evidence |
| All seven A01 fixture families | qualified | 7/7 families match frozen counts and logical digests |
| A05 comparison reference | qualified with limitations | equivalent fixture, includes indexes/WAL/auxiliary/replay bytes; single Linux run, separate compact/Zstd prototypes, no combined measurement |
| A03 parity result for candidate layout | **pending** | linked oracle tests exist at A03 commit, but no candidate result covers a production compact+Zstd layout |
| A04 fault result for candidate layout | **pending** | linked fault harness tests cover current SQLite baseline, but no candidate result covers the proposed layout |
| A06 evidence gate | **pending** | `eligible_for_approval: false`, `approved: false`; missing native proof, Linux binary hashes, candidate parity and candidate fault evidence |
| Final Beads design approval | **pending — orchestrator-owned** | A06 performs no Beads writes; orchestrator records/approves after independent verification |

No component of this report claims production readiness from exploratory A05 prototypes. C/D remain dependent on orchestrator-owned design approval; if the orchestrator rejects compact SQLite with in-store Zstd, C/D must be explicitly revised or blocked before coding.

## Reproduce and validate

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_v2_a06_*.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_benchmark_macos_cockpit.py' -v
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_baseline.py \
  --fixture-set smoke --pretty --output /tmp/opencode/storage-v2-a06-smoke.json
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_baseline.py \
  --fixture-set full --pretty --output /tmp/opencode/storage-v2-a06-full.json
git diff --check
```

Named regression tests cover provenance/source-SHA/binary-digest/native-arm64-proof controls (`v2_a06_provenance`), all-seven-family count/digest requirements with favorable-subset and tamper negatives (`v2_a06_fixtures`), gate approval controls requiring comparison, parity and fault evidence plus orchestrator ownership (`v2_a06_gate`), and self-contained responsive light/dark report validation (`v2_a06_reports_present_and_self_contained`).

## Native Apple Silicon and release-binary handoff

Run from the frozen integrated source SHA in a fresh worktree (no operator files, no network beyond toolchain/package setup already present):

```sh
set -euo pipefail
BASE=4898aa107708ccbde590e810ddee3940c84861fa

# 1. Native Apple Silicon host only — fail rather than mislabel Linux.
test "$(uname -s)" = Darwin
test "$(uname -m)" = arm64
git checkout --detach "$BASE"
rustup toolchain install 1.100.0 --profile minimal
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
  cargo build --release --locked --target-dir "$RUNNER_TEMP/a06-target" \
  --bin agenturm --bin agenturm-plugin-host
shasum -a 256 "$RUNNER_TEMP/a06-target/release/agenturm" \
  "$RUNNER_TEMP/a06-target/release/agenturm-plugin-host"
python3 scripts/storage_v2_baseline.py \
  --emit-provenance "$RUNNER_TEMP/a06-provenance-macos.json" \
  --source-sha "$BASE" --binary-dir "$RUNNER_TEMP/a06-target/release" \
  --build-command "cargo build --release --locked --bin agenturm --bin agenturm-plugin-host"

# 2. Linux reference host.
git checkout --detach "$BASE"
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}" \
  cargo build --release --locked --target-dir /tmp/opencode/agenturm-v2-target-A06 \
  --bin agenturm --bin agenturm-plugin-host
python3 scripts/storage_v2_baseline.py \
  --emit-provenance /tmp/opencode/a06-provenance-linux.json \
  --source-sha "$BASE" --binary-dir /tmp/opencode/agenturm-v2-target-A06/release \
  --build-command "cargo build --release --locked --bin agenturm --bin agenturm-plugin-host"

# 3. Combine on one qualifying host; Linux-only input remains pending.
PYTHONDONTWRITEBYTECODE=1 python3 scripts/storage_v2_baseline.py \
  --source-sha "$BASE" --fixture-set full --pretty \
  --provenance /tmp/opencode/a06-provenance-linux.json \
  --provenance "$RUNNER_TEMP/a06-provenance-macos.json" \
  --output /tmp/opencode/storage-v2-a06-combined.json
# Check provenance.qualification.status == "qualified" and
# qualification_gate still requires candidate parity/fault results.
```

The readiness for A03/A04 candidate results still requires running the linked equivalence and fault suites against the implemented compact+Zstd layout (for example `cargo test --locked -p agenturm-store v2_a03_ -- --nocapture` and `cargo test --locked -p agenturm-store v2_a04_ -- --nocapture` after production wiring) and attaching their results before orchestrator approval.

## Open risks and limitations

- Native Apple Silicon evidence is absent in this environment; the Linux x86_64 record is explicitly `linux-reference` and cannot satisfy the Mac hardware/provenance gate.
- Release binaries were not built for this Python/docs qualification; binary hashes are missing and no full binary A01 archive was generated. A01 projection counts/digests are exact for the frozen synthetic expected data, not evidence of native packaging or OS behavior.
- A05 covers only `standard-smoke` on one Linux x86_64 host with single fresh-process samples; repeat-run ingest timings varied materially, and there is no sustained load, retention soak, migration, crash-recovery, or Windows/macOS measurement.
- Compact SQLite and in-store Zstd blocks were measured separately; the combined design's footprint and performance remain unmeasured hypotheses for C/D.
- A03 equivalence tests and A04 fault tests are linked at their commits but have no candidate results attached and do not yet exercise the proposed production layout.
- `redb` and Dolt are unsupported/unmeasured (`null`, never zero), and optional DuckDB/Parquet is non-equivalent for transactional concurrent readers.
- Final design approval belongs to the orchestrator in Beads and remains pending; A06 does not write Beads or authorize production changes.
