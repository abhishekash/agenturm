# Agenturm V2 Follow-up Storage Contract

**Status:** Implemented follow-up format family v3/v4/v5 (E06 rollups unadvertised opt-in); v6 proposal only
**Base:** `89f6fd43f2c462ad16643825edb397c26f87e811` (C25 merged)
**Scope:** Explicit compact-library formats only; no application-store cutover

## Decision

The follow-up tasks target the explicit SQLite `CompactStore`, not legacy
`Store::open`, and use one fresh-only compact format family:

- **Format version 3** for D02, D06, E05 and E06 schema objects.
- **Format version 4** for D03 exact evidence locators.
- **Format version 5** for compact content and metadata grants.

Every version keeps SQLite `user_version=36` and the existing compact format
marker `agenturm.storage-v2.schema-36.compact`; the private
`storage_format_version` is `3`, `4` or `5` respectively.

This is a forward-only schema family, not a migration:

- Format-v1 and format-v2 object inventories remain exact and unchanged, and
  retain only their original advertised capabilities.
- Format-v3 preserves v2 and adds the exact D02/D06/E05/E06 objects listed
  below. Format-v4 preserves v3 and adds only the D03 exact evidence locator
  ledger. Format-v5 preserves v4 and widens only the fresh content-grant
  constraint to allow approved metadata kinds; compact content and metadata
  grant APIs require format v5.
- `open_existing` continues to open valid files of any supported format version
  without rewriting them.
- Existing `create_fresh` behavior remains v2 for source and behavior
  compatibility. Distinct `create_fresh_v3`, `create_fresh_v4` and
  `create_fresh_v5` paths create the later shapes.
- No automatic migration between compact format versions, `Store::open` switch,
  app-startup switch, collector routing change, or v1 fallback is permitted.
- A call to an operation gated to a format version not present in the opened
  file returns the typed unsupported-capability error before issuing SQL.

The v3/v4/v5 APIs are available only through the explicit `CompactStore` handle,
after the current private database, writer-lease and owner-only permissions
checks. The existing C24 zero-argument `CompactStore::supported_capabilities()`
API is preserved. `available_capabilities(&self)` reports the opened file's
exact version-specific capability set.

There is currently no compact-aware backup/restore API: the existing backup
surface is the legacy schema-35 `Store` path. Do not send compact files through
it. `BackupRestore` is not in any v1-v5 advertised capability set;
backup/restore remains unavailable for explicit compact files until D07 adds a
compact-aware path, per the Beads dependency graph. D07 must validate all
compact schema objects and payloads, and disable grants in the restored copy
without changing the source.

## Frozen schema, capabilities, and module interfaces

The family marker remains `agenturm.storage-v2.schema-36.compact`; shape
selection uses that marker, `storage_schema_version=36`, and the exact
`storage_format_version`. Validation dispatches to separate canonical object
inventories:

- v1: exact C24 inventory, unchanged.
- v2: exact C25 inventory, unchanged (v1 plus telemetry admission and push
  export).
- v3: exact v2 inventory plus these exact objects (definitions are fixed by
  the module fragments at their task commits): tables
  `agenturm_evidence_blocks`, `agenturm_v3_replay_blocks`,
  `agenturm_v3_replay_overflow`, `agenturm_v3_replay_manifest`,
  `agenturm_work_summaries`,
  `agenturm_e06_usage_rollups`, and `agenturm_e06_host_rollups`; indexes
  `agenturm_evidence_blocks_by_owner`,
  `agenturm_work_summaries_by_snapshot`,
  `agenturm_e06_usage_rollups_by_watermark`, and
  `agenturm_e06_host_rollups_by_watermark`. The replay module declares no
  secondary indexes; each of its three `WITHOUT ROWID` tables is keyed by its
  primary key. The five
  fragments are D02, D06, E05, and the two E06 reducer fragments. Never derive
  the v2 expected inventory from the v3 schema.
- v4: exact v3 inventory plus only the D03 exact evidence locator ledger:
  tables `agenturm_v4_observation_locators` and
  `agenturm_v4_locator_manifest`, and index
  `agenturm_v4_observation_locators_by_sequence`.
- v5: exact v4 inventory with only the fresh content-grant constraint widened
  to admit approved content and metadata kinds; compact content/metadata grant
  operations require format v5.

The replay lookup budget is normative: an overflow digest read is one exact
`(source_id,event_id,revision)` primary-key probe; the surrounding replay lookup
also performs bounded compressed-candidate/successor checks and may decode one
candidate frame. Compressed lookup uses the `(source_id,last_event_id)` primary-key range,
inspects no more than two candidate headers, and decodes no more than one
128-KiB frame (at most 256 records and 128 KiB raw payload). More than one
matching range or any overlap/overflow ambiguity returns corruption, not
absence. Batch emptiness uses an indexed `EXISTS` probe, never `COUNT(*)`.
Ordinary replay lookups and writes do not scan all replay rows or decode
unbounded frames. The explicit integrity path is the exception: it enumerates
sources in pages of 64, then streams all block and overflow rows for each
source, decoding one bounded frame at a time. Per-source work is unbounded in
row count, though frame size and working memory are bounded. A
bounded exact lookup cannot detect a deleted locator or a locator whose
corrupted range has moved entirely before the lookup key. The orchestrator-owned
v3 logical integrity path must separately validate source-wide locator/frame
consistency and compare stored revisions with the per-source expected-count
manifest before making a replay-index integrity claim. The manifest detects
replay-row count mismatches, including unilateral row or whole-frame deletion,
provided the manifest remains present and unchanged. It does not identify
count-preserving substitutions that also disagree with the latest-retired
projection are detected by the orchestrator's projection check. The manifest
and projection are unkeyed mutable state, not an authenticity commitment;
coordinated rewrites can evade detection. If every replay row, manifest and
corresponding latest-retired projection row for a source are deleted together,
the source is no longer enumerated and that deletion is undetectable. This path
does not validate every v3 table or payload; whole-store integrity, backup or
qualification claims must also invoke all other v3 validators. SQLite
structural integrity and schema validation alone are insufficient to establish
locator/frame consistency or row-count coverage. D07 owns the
compact backup validation and D08 must not count an unvalidated D06 index as
passing corruption safety. This scope is explicit: the per-lookup fail-closed
guarantee covers corruption within its indexed candidate/successor probe, not
corruption outside that probe.

The C24 `supported_capabilities()` method and
`SUPPORTED_COMPACT_CAPABILITIES` remain the exact six-item v1 list. The
instance-level `available_capabilities(&self)` sets are:

| Version | Exact advertised capability set | Additional format-gated surface |
|---|---|---|
| v1 | `BatchAdmission`, `ObservationHistory`, `TurnHistory`, `WorkerHistory`, `SessionRoster`, `UsageProjection` | Baseline compact schema and APIs |
| v2 | v1 plus `TelemetryAdmission`, `PushExport` | v2 telemetry admission and push export |
| v3 | v2 plus `EvidenceBlocks` only | D02/D06/E05/E06 schema; D06 replay/index wiring, E05 test-only hooks, and unadvertised E06 opt-in rollup lifecycle |
| v4 | v3 plus `ExactEvidenceLocators` | D03 exact locator ledger; unlocated evidence archival is disabled |
| v5 | Same exact set as v4 | Compact content and metadata grants gated on format v5; `ContentGrants` is not advertised |

`ReplayIndex`, `WorkSummaries`, `UsageRollups`, `HostRollups` and
`ContentGrants` remain unadvertised in every v1-v5 set. Existing capability
variants keep their semantics; do not add unadvertised variants to an existing
set. Advertising or enabling rollups on compact files requires the explicit v6
contract below. Every version-gated operation calls `require_capability` or its
format gate before SQL. It returns `StoreError::UnsupportedCompactCapability`
and performs no write when the opened file lacks that version or capability.
Capability lists are not unions across file versions. This rule applies to
production-facing operations.

E06 usage/host rollup tables exist in the v3 schema, but E06 lifecycle APIs are
never advertised or activated by v1-v5 capabilities or default admission. They
require explicit non-advertised opt-in on a fresh empty private v3+ store and an
explicitly configured rollup calendar before admissions; the persisted
`e06.rollup_lifecycle_opt_in` marker lets interrupted retention resume.
Pre-existing v1-v5 histories remain gated and never report incomplete totals.
Calendar configuration applies only to future admissions: reconfiguring does
not reassign stored buckets, and corrections to an existing rollup locator
resolve against its original target bucket identity. E06 locators bound each
row's target count, byte size and identity lengths, but they are deliberately
exempt from observation-retention deletion: bucket tombstones and expired-key
indexes persist so a later moved correction is recognized and cannot double
count folded evidence. Opt-in stores therefore accept `agenturm_store_meta`
locator metadata growth proportional to admitted E06 events even after
observations are pruned.

**Integration status (2026-12-22):** the v3, v4 and v5 fresh stores validate
their exact inventories. Fresh v3/v4/v5 files advertise `EvidenceBlocks` and
`WorkSummaries` (v4/v5 also advertise `ExactEvidenceLocators`); `ReplayIndex`,
`UsageRollups` and `HostRollups` are not advertised on this base. E05
work-summary admission, correction, bounded backfill, recheck and authorized
snapshot-fenced read lifecycle are integrated production APIs re-exported from
`agenturm_store`; no `#[cfg(test)]` E05 facade helpers remain. The production
compact retention-prune hook is **not** integrated on this base: E05 provides
`recheck_work_summaries_in` and `recheck_work_summaries`, and tests use a
bounded test-only retention-state helper; no compact `Retention` capability is
advertised. Deferred production prune integration is tracked under F01/F03/F05
and remains required before claiming a complete E05 retention lifecycle. D06
replay/index validation is wired into admission and integrity orchestration but
is not advertised as a standalone capability. Fresh-v4 adds
`ExactEvidenceLocators` and disables unlocated evidence archival. Fresh-v5 adds
compact content and metadata grant APIs gated on format v5. E06's admission,
correction, reconfiguration, retention and authorized-read lifecycle is
implemented behind its explicit fresh-empty opt-in above and remains
unadvertised. The v1/v2 inventories and `create_fresh` behavior remain
unchanged.
The current `check_integrity()` validates SQLite structure and D06 replay
consistency, but does not scan D02 evidence BLOBs; D02 headers and frames are
validated when blocks are read. Do not treat this as whole-store payload
integrity or qualification evidence.

The module boundary is a validated SQLite transaction, not a path or a raw
connection. Mutating functions do not begin or commit transactions; the
orchestrator-owned facade owns the atomic boundary. Read helpers perform no
authorization and cannot widen scope. The required internal function shapes
below are the minimum integration surface; the modules may expose companion
helpers for batching, revision checks and schema validation:

```rust
// evidence_blocks.rs
pub(crate) fn archive_evidence_records_in(
    tx: &rusqlite::Transaction<'_>,
    records: &[EvidenceRecord],
    archived_at_unix_ns: u64,
) -> Result<EvidenceArchiveReport, EvidenceBlockError>;
pub(crate) fn read_evidence_blocks_in(
    tx: &rusqlite::Transaction<'_>,
    owner: &EvidenceOwner,
    limit: usize,
) -> Result<Vec<StoredEvidenceBlock>, EvidenceBlockError>;

// replay_index.rs
pub(crate) fn prior_event_digest_in(
    tx: &rusqlite::Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<[u8; 32]>, ReplayIndexError>;
pub(crate) fn record_retired_event_in(
    tx: &rusqlite::Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
    digest: [u8; 32],
) -> Result<(), ReplayIndexError>;
pub(crate) fn validate_source_integrity_in(
    tx: &rusqlite::Transaction<'_>,
    source_id: &str,
) -> Result<(), ReplayIndexError>;

// work_summary.rs
pub(crate) fn apply_summary_update_in(
    tx: &rusqlite::Transaction<'_>,
    update: &WorkSummaryUpdate,
) -> Result<(), WorkSummaryError>;
pub(crate) fn query_work_summaries_in(
    tx: &rusqlite::Transaction<'_>,
    query: &WorkSummaryQuery,
    snapshot: agenturm_kernel::ReadSnapshot,
) -> Result<WorkSummaryPage, WorkSummaryError>;

// usage_rollup.rs and host_rollup.rs
pub(crate) fn apply_usage_rollup_in(
    tx: &rusqlite::Transaction<'_>,
    update: &UsageRollupUpdate,
) -> Result<(), RollupError>;
pub(crate) fn apply_host_rollup_in(
    tx: &rusqlite::Transaction<'_>,
    update: &HostRollupUpdate,
) -> Result<(), RollupError>;
pub(crate) fn query_usage_rollups_in(
    tx: &rusqlite::Transaction<'_>,
    query: &UsageRollupQuery,
    snapshot: agenturm_kernel::ReadSnapshot,
) -> Result<UsageRollupPage, RollupError>;
pub(crate) fn query_host_rollups_in(
    tx: &rusqlite::Transaction<'_>,
    query: &HostRollupQuery,
    snapshot: agenturm_kernel::ReadSnapshot,
) -> Result<HostRollupPage, RollupError>;
```

Module-owned types may add fields but cannot weaken these boundaries. Each
module exposes a module-local `SCHEMA_FRAGMENT` for one-time v3 composition.
Adding public facade methods and registering those fragments are
orchestrator-owned. Public read methods accept an explicit authorized scope
and `Option<ReadSnapshot>`. The facade revalidates the current `ContentGrant`
for the exact source scope inside the same read fence before returning private
evidence; the D02 helper itself is not authorization. E06 uses a pinned
`ReadSnapshot` when supplied. If a bucket cannot prove coverage at that
watermark, it returns explicit partial/unavailable coverage, never current
totals masquerading as historical values.
Any helper error after writes begin aborts the entire outer transaction. The
facade must never commit a partially applied archive, replay, summary or
rollup operation.

For private evidence, the D02 facade receives both the expected
`ContentGrantScope` and caller's `ContentGrant`. It checks that the grant's
embedded scope equals the expected scope, fetches the currently enabled grant
for that exact `(source_id, ContentKind, source_fingerprint)` inside the same
SQLite read transaction, and requires exact equality with the supplied grant.
Absent, revoked, stale, differently fingerprinted, or wrong-kind grants fail
closed before any block BLOB is read. `EvidenceOwner.source_id` must equal the
grant scope's source ID; `access_domain` must equal the lowercase hex encoding
of the current grant's 32-byte `binding_fingerprint()`; session scope is
separately checked against the authorized query. The adapter does not supply
or derive this binding. A successful authorization is rechecked at the
disclosure fence, not merely when evidence is admitted.

E06 snapshot arguments first pass the existing compact `ReadSnapshot`
resolver. Future, expired/below-retention-floor, or wrong-incarnation tokens
return the existing typed snapshot errors (`StoreError::Invalid` for a future
token, `ExpiredHistorySnapshot` below the retention floor, and
`SnapshotReplaced` for a wrong incarnation); they are not converted to bucket
coverage. Contribution selection and correction state are evaluated as of the
resolved watermark. Only a valid token for which a rollup lacks complete
historical coverage may return partial or unavailable bucket coverage.

## Schema capability set

Format v3 preserves the existing v2 tables and supported C07–C09,
telemetry-admission and push-export behavior, then adds exact D/E schema objects
for these capabilities:

1. **D02 — evidence blocks:** an in-database bounded frame BLOB table. A block
    has one exact source/session/access-domain owner, codec/frame version,
    checksum, a 32-byte `header_digest`, record count, compressed and
    uncompressed lengths, time bounds, archive time and encoded frame.
    `header_digest` is SHA-256 over the canonical owner, time bounds and exact
    D01 frame bytes. Its normative input is the domain separator
    `agenturm-v2-d02-evidence-header\0`, followed by length-prefixed UTF-8
    source ID, a session-presence byte (`0` absent, `1` present; absent adds no
    session length or bytes), and when present a length-prefixed UTF-8 session
    ID, length-prefixed UTF-8 access domain, first and last
    timestamps as little-endian `u64`, and the length-prefixed exact frame;
    every length is an eight-byte little-endian `u64`. SHA-256 of those bytes
    is the digest. This binds duplicated metadata to the frame and detects
    independent corruption, but is unkeyed and is not an authenticity boundary
    against a writer that can recompute it. `read_evidence_blocks_in` verifies
    every duplicated header and returns `StoredEvidenceBlock` values including
    decoded records; it never exposes an unverified frame. Its row limit is
    `1..=8`, each frame is at most 524,344 bytes and each decoded block at most
    262,144 bytes, so one call reads at most 4,194,752 stored frame bytes and
    2,097,152 decoded record bytes, excluding small fixed metadata. Archive
    batches accept at most 4,096 inputs and build codec-bounded blocks of at
    most 128 records and 262,144 uncompressed bytes. Source-wide scope is
    distinct from session scope. Cross-source or cross-access-domain grouping
    is forbidden. Oversized records remain on the hot path and are reported by
    original input index.
2. **D06 — replay index:** exact retired-event identity and digest information
   sufficient to preserve request replay, event conflict, revision and
    post-retention correction semantics. The logical key is exact
    `(source, event, revision)`; the digest is the full 32-byte SHA-256 value.
    Existing request receipts and history-batch identity remain authoritative.
    The third D06 table, `agenturm_v3_replay_manifest`, stores an exact
    nonnegative retired-revision count per source. A new exact retired revision
    increments that count in the same caller-owned transaction; exact replay
    does not. The logical integrity scan streams each source's bounded frames
    and overflow rows, validates frame checksums and exact locator bounds,
    checks range/tier consistency, and compares actual revision count with the
    manifest. A missing manifest while replay rows remain, or any count
    mismatch, fails closed. The count and
    frame checksums are unkeyed mutable state, not authentication against a
    writer able to rewrite data and recompute them; this is corruption
    detection, not a tamper-proof commitment. No TTL-only deletion, truncated
    hash, probabilistic-only membership check, overlapping per-source block
    ranges, or ambiguous duplicate state between compressed blocks and exact
    overflow. Any such state fails closed rather than returning "not found."
3. **E05 — work summaries:** typed provider-neutral summaries keyed by exact
   source/session/worker/turn scope, with schema version, contributing history
   watermark, coverage and exact evidence references. Persisted summaries
   contain no prompt, command, private payload or provider-specific inference.
   The reducer persists only its typed input and is not a text-redaction
   boundary: the orchestrator-owned producer/facade must construct neutral,
   bounded metadata and must never pass raw prompt/command/private payload text
   into free-form label fields. Corrections update all affected scopes
   atomically; reads cannot substitute a current summary for a pinned
   historical snapshot.
4. **E06 — usage and host rollups:** bounded daily usage and hourly host
   aggregates. Bucket identity includes source/scope, timezone identity,
   local label and half-open UTC start/end bounds, so DST transitions are
   unambiguous. Usage preserves native/span deduplication, per-counter
   known-counts, reported costs by currency and explicit coverage. Host metrics
   retain unit, count, min, max and exact sum only for supported additive
   metrics. Exact event/revision contribution state makes replay and correction
    idempotent, including stale replay after a correction moves a contribution
    to another bucket; retention folds details once and reports unverifiable
    corrections rather than inventing totals.

Concrete DDL belongs to one compact-v3 schema bundle, composed in one place and
used by both fresh creation and exact-shape validation. Each worker defines
one or (E06) two isolated module schema fragments and transaction-level helpers, but may not
register DDL, change format markers, edit shared schema validators, or wire
cross-module hooks. The orchestrator owns the final object inventory and
coordinates all fragments before v3 is exposed. Format v4 adds only the D03
locator ledger fragment, and format v5 widens only the fresh content-grant
constraint for approved metadata kinds.

## Format v6 contract (proposal; not implemented)

No compact format v6 is created or opened. Advertising or enabling E06 usage
and host rollups requires a new explicit format v6 contract rather than
changing v1-v5 inventories or treating pre-existing history as complete:

- **Exact inventory and capabilities:** define the exact v6 schema inventory
  and capability set by adding `UsageRollups` and `HostRollups` to the v5
  capability set, while leaving v1-v5 inventories, advertised sets and
  `create_fresh` behavior unchanged.
- **Fresh-only lifecycle plus legacy handling:** provide a fresh-only v6 path
  and either deterministic backfill of pre-existing observations into rollup
  buckets under a persisted, explicitly configured calendar, or an explicit
  incomplete legacy-history marker. Pre-existing histories must never report
  incomplete totals as complete.
- **Zero-timestamp policy:** document and enforce a zero-timestamp policy that
  never silently buckets an unbucketable event at Unix epoch 1970.
- **Bounded lifecycle:** preserve the per-event locator with bounded row size,
  target count and identity lengths plus cursor-driven retention lifecycle
  validated by the E06 implementation, including explicit calendar
  reconfiguration, correction against original target bucket identity,
  tombstoned revisions, derived partial-coverage reasons and resumable
  retention. Retained locator rows are not bounded by retention count because
  folded bucket evidence needs original target identities to prevent late
  moved corrections from double counting.
- **Validation and scope:** validate v6 creation/reopen/exact-shape checks,
  authorized snapshot reads, rollback and corruption behavior, and prove v1-v5
  files remain unchanged and gated. A v6 contract does not imply production
  wiring, application cutover, provider-specific branches or C10 qualification.

Until that contract is implemented, v1-v5 inventories, reopened historical
stores, default admission and unopted fresh stores remain unchanged, and
`UsageRollups`/`HostRollups` stay unadvertised.

## Ownership and integration

| Work | Worker-owned paths | Orchestrator-owned integration |
|---|---|---|
| D02 | `evidence_blocks.rs`, D02 synthetic tests | v3 DDL/shape validation; `CompactStore` API and capability |
| D06 | `replay_index.rs`, D06 synthetic tests | v3 DDL/shape validation; exact admission/replay and retention hooks; any affected compact projections |
| E05 | `work_summary.rs` and E05 synthetic tests | v3 DDL/shape validation; admission/correction, prune, maintenance/backfill and snapshot-fenced read hooks |
| E06 | `usage_rollup.rs`, `host_rollup.rs`, bucket helper and E06 tests | v3 DDL/shape validation; transactional admission/correction/retention and bounded authorized reads |

No worker edits `lib.rs`, `v2_candidate.rs`, shared admission/retention/
maintenance/read paths, backup shape validation, schema-version constants,
manifests or `Cargo.lock`. Workers can implement against a frozen connection
contract and local schema fragment with synthetic fixtures. Integration is
serialized by the orchestrator.

## Required invariants and integration order

1. Freeze the v3 schema object inventory and the five module-to-store function
   signatures before any worker changes shared code.
2. Implement D02, D06, E05 and E06 in non-overlapping module/test scopes.
   Preserve existing isolated worktrees; review and reuse their code rather
   than replacing it.
3. In one orchestrator-owned integration, add the v3 DDL and exact validator,
   the distinct fresh-v3 constructor, and per-version capabilities. Keep
   malformed or partial v3 files fail-closed.
4. Wire all transaction hooks: schema and indexes first; then admission and
   correction, retention/maintenance, and snapshot/access-fenced reads.
   Archive blocks are not used to remove hot evidence until D03/D04/D05 provide
   exact locators, atomic compaction and unified readers.
5. Add compact v3 corruption checks to schema/store integrity validation. Do
   not claim backup/restore support here: D07 owns the new compact-aware
   backup/restore path and grant-disable-on-restore behavior; the legacy
   schema-35 backup path remains unchanged and rejects compact files.
6. Verify with synthetic v1, v2 and v3 files: exact inventories, v1/v2 byte
   stability, typed unsupported operations, v3 create/reopen, rollback,
   writer-lease/private-mode failure, request/event replay conflicts,
   correction/retention races, timezone/DST, summary snapshot fences,
   authorization and schema integrity. D07 later adds versioned v3
   backup/restore, BLOB/rollup corruption and grant-disable-on-restore tests.
   Run focused tests, the full store suite, workspace tests, Clippy, formatting
   and diff checks before merge.

No technical C10 qualification is implied. The accepted iterative result is
allocated-file savings only; raw-byte reduction and the waived broader campaign
remain unproven. Application startup and collectors remain on legacy storage.
