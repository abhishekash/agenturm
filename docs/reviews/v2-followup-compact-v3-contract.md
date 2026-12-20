# Agenturm V2 Follow-up Storage Contract

**Status:** Orchestrator proposal for D02, D06, E05 and E06
**Base:** `89f6fd43f2c462ad16643825edb397c26f87e811` (C25 merged)
**Scope:** Explicit compact-library format only; no application-store cutover

## Decision

The four follow-up tasks target the explicit SQLite `CompactStore`, not legacy
`Store::open`, and share one new, fresh-only compact format contract: **format
version 3**. The target SQLite `user_version` remains 36 and the existing
compact format marker remains `agenturm.storage-v2.schema-36.compact`; the
private `storage_format_version` becomes `3`.

This is a forward-only schema addition, not a migration:

- Format-v1 and format-v2 object inventories remain exact and unchanged.
- `open_existing` continues to open valid v1/v2 files without rewriting them.
- Existing `create_fresh` behavior remains v2 for source and behavior
  compatibility. A distinct `create_fresh_v3` path creates the new shape.
- No automatic v1/v2-to-v3 migration, `Store::open` switch, app-startup switch,
  collector routing change, or v1 fallback is permitted.
- A v1/v2 call to a v3-only operation returns the typed unsupported-capability
  error before issuing SQL.

The v3 API is available only through the explicit `CompactStore` handle, after
the current private database, writer-lease and owner-only permissions checks.
The existing C24 zero-argument `CompactStore::supported_capabilities()` API is
preserved. `available_capabilities(&self)` reports the opened file's actual
version-specific capabilities.

## Schema capability set

Format v3 preserves the existing v2 tables and supported C07–C09,
telemetry-admission and push-export behavior, then adds exact D/E schema objects
for these capabilities:

1. **D02 — evidence blocks:** an in-database bounded frame BLOB table. A block
   has one exact source/session/access-domain owner, codec/frame version,
   checksum, record count, compressed and uncompressed lengths, time bounds,
   archive time and the encoded frame. The BLOB is verified against every
   duplicated header before returning records. Source-wide scope is distinct
   from session scope. Cross-source or cross-access-domain grouping is
   forbidden. Oversized records remain on the hot path and are reported.
2. **D06 — replay index:** exact retired-event identity and digest information
   sufficient to preserve request replay, event conflict, revision and
   post-retention correction semantics. The logical key is exact
   `(source, event, revision)`; the digest is the full 32-byte SHA-256 value.
   Existing request receipts and history-batch identity remain authoritative.
   No TTL-only deletion, truncated hash or probabilistic-only membership check.
3. **E05 — work summaries:** typed provider-neutral summaries keyed by exact
   source/session/worker scope, with schema version, contributing history
   watermark, coverage and exact evidence references. Persisted summaries
   contain no prompt, command, private payload or provider-specific inference.
   Corrections update all affected scopes atomically; reads cannot substitute a
   current summary for a pinned historical snapshot.
4. **E06 — usage and host rollups:** bounded daily usage and hourly host
   aggregates. Bucket identity includes source/scope, timezone identity,
   local label and half-open UTC start/end bounds, so DST transitions are
   unambiguous. Usage preserves native/span deduplication, per-counter
   known-counts, reported costs by currency and explicit coverage. Host metrics
   retain unit, count, min, max and exact sum only for supported additive
   metrics. Exact event/revision contribution state makes replay and correction
   idempotent; retention folds details once and reports unverifiable corrections
   rather than inventing totals.

Concrete DDL belongs to one compact-v3 schema bundle, composed in one place and
used by both fresh creation and exact-shape validation. Each worker may define
an isolated module schema fragment and connection-level helpers, but may not
register DDL, change format markers, edit shared schema validators, or wire
cross-module hooks. The orchestrator owns the final object inventory and
coordinates all fragments before v3 is exposed.

## Ownership and integration

| Work | Worker-owned paths | Orchestrator-owned integration |
|---|---|---|
| D02 | `evidence_blocks.rs`, D02 synthetic tests | v3 DDL/shape validation; `CompactStore` API and capability; backup/restore validation |
| D06 | `replay_index.rs`, D06 synthetic tests | v3 DDL/shape validation; exact admission/replay and retention hooks; any affected compact projections |
| E05 | `work_summary.rs` and E05 synthetic tests | v3 DDL/shape validation; admission/correction, prune, maintenance/backfill and snapshot-fenced read hooks |
| E06 | `usage_rollup.rs`, `host_rollup.rs`, bucket helper and E06 tests | v3 DDL/shape validation; transactional admission/correction/retention and bounded authorized reads |

No worker edits `lib.rs`, `v2_candidate.rs`, shared admission/retention/
maintenance/read paths, backup shape validation, schema-version constants,
manifests or `Cargo.lock`. Workers can implement against a frozen connection
contract and local schema fragment with synthetic fixtures. Integration is
serialized by the orchestrator.

## Required invariants and integration order

1. Freeze the v3 schema object inventory and the four module-to-store function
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
5. Extend backup/restore and integrity validation to cover every v3 object and
   BLOB, without changing valid v1/v2 backups or adding grants on restore.
6. Verify with synthetic v1, v2 and v3 files: exact inventories, v1/v2 byte
   stability, typed unsupported operations, v3 create/reopen, rollback,
   writer-lease/private-mode failure, request/event replay conflicts,
   correction/retention races, timezone/DST, summary snapshot fences,
   authorization and backup/restore. Run focused tests, the full store suite,
   workspace tests, Clippy, formatting and diff checks before merge.

No technical C10 qualification is implied. The accepted iterative result is
allocated-file savings only; raw-byte reduction and the waived broader campaign
remain unproven. Application startup and collectors remain on legacy storage.
