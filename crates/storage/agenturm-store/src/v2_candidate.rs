//! Explicit opt-in production entrypoint for the compact Storage V2 store.
//!
//! This backend composes the real C05 admission schema, C06 indexes, C09
//! auxiliary projections, and C02 history identity with the C07 history, C08
//! roster, and C09 usage readers. `CompactStore` is the explicit compact API;
//! ordinary `Store::open`, `Store::open_collector`, and `Store::open_read_only`
//! also validate and dispatch schema-36 compact files to those readers, while
//! existing schema-35 histories remain on the legacy path. The fresh-create
//! entrypoint reserves a new file and returns a handle only after every
//! schema/version contract validates; later opens validate the exact compact
//! format without initializing or migrating the file.
//! The public compact surface includes C05 batch admission, C07 paged
//! observation reads, C08 session/roster reads, C09 usage reads, C10 telemetry
//! and push-export admission, source/history identity inspection, plus a fresh-
//! only v3 D02 evidence-block facade and integrated E05 work-summary lifecycle
//! on format v3+. D03 exact locator resolution, other v3 target capabilities,
//! and complete admission-derived E06 lifecycle integration are not implied.
//! It is not a full replacement for `Store`.
//!
//! The compact file uses SQLite `user_version` 36 and a distinct format marker.
//! It does not relabel or convert a schema-35 database, switch the legacy
//! default, or fall back to V1 for unsupported compact capabilities.
//!
//! E06 usage/host rollup lifecycle APIs are unadvertised and never activated by
//! the v1-v5 capability inventories or default admission. They require an
//! explicit non-advertised opt-in on a fresh, empty, private v3+ store and an
//! explicit rollup calendar before admission; that opt-in marker is persisted so
//! an interrupted retention job can resume after a crash, while pre-existing
//! v1-v5 histories remain gated and never report incomplete rollup totals. The
//! calendar applies only to future admissions: reconfiguring it does not
//! retroactively reassign stored buckets, which retain their original zone and
//! label identity.
//!
//! Advertising or enabling these capabilities for existing formats requires a
//! new explicit format version (v6) contract, not an inventory change to v1-v5:
//! v6 must define an exact capability inventory adding `UsageRollups` and
//! `HostRollups` to v5, a fresh-only creation path plus either deterministic
//! backfill of pre-existing observations into rollup buckets under a persisted,
//! explicitly configured calendar or an explicit incomplete legacy-history
//! marker, a documented zero-timestamp policy that never silently assigns 1970,
//! and the bounded per-event locator and cursor-driven retention lifecycle
//! validated here. Until that contract is implemented, v1-v5 inventories,
//! reopened historical stores, and unopted admission remain unchanged.
//!
//! C10's alternate hybrid-index and unbounded-usage probes remain
//! `cfg(test)` diagnostics and are not part of this production contract.

#![allow(dead_code)]

use crate::content_grant::{self, ContentGrantScope, MetadataGrant, MetadataGrantScope};
use crate::evidence_blocks;
use crate::evidence_blocks::{
    EvidenceArchiveReport, EvidenceBlockError, EvidenceOwner, EvidenceRecord, StoredEvidenceBlock,
};
use crate::evidence_locator;
use crate::host_rollup::{self, HostRollupPage, HostRollupQuery};
use crate::replay_index;
use crate::rollup_bucket::RollupCalendar;
use crate::usage_rollup::{self, UsageRollupPage, UsageRollupQuery};
use crate::v2_admission::{self, AdmissionError};
use crate::v2_history;
use crate::v2_identity;
use crate::v2_indexes;
use crate::v2_projections;
use crate::v2_receipts::AdmissionOutcome;
use crate::v2_roster;
use crate::v3_integrity;
use crate::work_summary;
use crate::{
    CommitOutcome, ObservationBatch, Result, SessionPage, SessionQuery, StoreError,
    TelemetryBinding, TelemetryLogTextBinding, TelemetryPayloadRecord,
};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::retained_history::{UsageHistoryPage, UsageHistoryQuery};
use agenturm_kernel::{ExtensionId, ObservationPage, ObservationQuery};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::fmt::{self, Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use agenturm_storage_lease::WriterLease;

/// The compact target is schema 36. Private format metadata distinguishes the
/// compact layout from the legacy schema-36 wide layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CompactSchema36Contract {
    pub(crate) target_schema_version: i64,
    pub(crate) format_contract_version: i64,
    pub(crate) format_marker: &'static str,
}

pub(crate) const COMPACT_SCHEMA36_CONTRACT: CompactSchema36Contract = CompactSchema36Contract {
    target_schema_version: 36,
    format_contract_version: 2,
    format_marker: "agenturm.storage-v2.schema-36.compact",
};

pub(crate) const COMPACT_SCHEMA36_V1_CONTRACT: CompactSchema36Contract = CompactSchema36Contract {
    target_schema_version: COMPACT_SCHEMA36_CONTRACT.target_schema_version,
    format_contract_version: 1,
    format_marker: COMPACT_SCHEMA36_CONTRACT.format_marker,
};

/// Capabilities exposed by the explicit compact-store API. The unsupported
/// variants let callers fail closed when a runtime requires a wider `Store`
/// surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactCapability {
    BatchAdmission,
    ObservationHistory,
    SessionRoster,
    UsageProjection,
    TurnHistory,
    WorkerHistory,
    TelemetryAdmission,
    TelemetryPayloads,
    PushExport,
    EvidenceBlocks,
    ExactEvidenceLocators,
    ReplayIndex,
    WorkSummaries,
    UsageRollups,
    HostRollups,
    ContentGrants,
    Attention,
    Maintenance,
    Retention,
    BackupRestore,
    Migration,
    LinkedTraceProjection,
    MetricHistory,
    Evaluation,
    HostInventory,
}

impl CompactCapability {
    const fn label(self) -> &'static str {
        match self {
            Self::BatchAdmission => "batch admission",
            Self::ObservationHistory => "observation history",
            Self::SessionRoster => "session roster",
            Self::UsageProjection => "usage projection",
            Self::TurnHistory => "turn history",
            Self::WorkerHistory => "worker history",
            Self::TelemetryAdmission => "telemetry admission",
            Self::TelemetryPayloads => "telemetry payload bindings",
            Self::PushExport => "push export admission",
            Self::EvidenceBlocks => "evidence blocks",
            Self::ExactEvidenceLocators => "exact evidence locators",
            Self::ReplayIndex => "replay index",
            Self::WorkSummaries => "work summaries",
            Self::UsageRollups => "usage rollups",
            Self::HostRollups => "host rollups",
            Self::ContentGrants => "content grants",
            Self::Attention => "attention and request resolution",
            Self::Maintenance => "maintenance operations",
            Self::Retention => "retention",
            Self::BackupRestore => "backup/restore",
            Self::Migration => "migration",
            Self::LinkedTraceProjection => "linked trace projections",
            Self::MetricHistory => "metric history",
            Self::Evaluation => "evaluation",
            Self::HostInventory => "host inventory",
        }
    }
}

const V1_COMPACT_CAPABILITIES: &[CompactCapability] = &[
    CompactCapability::BatchAdmission,
    CompactCapability::ObservationHistory,
    CompactCapability::TurnHistory,
    CompactCapability::WorkerHistory,
    CompactCapability::SessionRoster,
    CompactCapability::UsageProjection,
];

pub const SUPPORTED_COMPACT_CAPABILITIES: &[CompactCapability] = V1_COMPACT_CAPABILITIES;

const V2_COMPACT_CAPABILITIES: &[CompactCapability] = &[
    CompactCapability::BatchAdmission,
    CompactCapability::ObservationHistory,
    CompactCapability::TurnHistory,
    CompactCapability::WorkerHistory,
    CompactCapability::SessionRoster,
    CompactCapability::UsageProjection,
    CompactCapability::TelemetryAdmission,
    CompactCapability::PushExport,
];

const V3_COMPACT_CAPABILITIES: &[CompactCapability] = &[
    CompactCapability::BatchAdmission,
    CompactCapability::ObservationHistory,
    CompactCapability::TurnHistory,
    CompactCapability::WorkerHistory,
    CompactCapability::SessionRoster,
    CompactCapability::UsageProjection,
    CompactCapability::TelemetryAdmission,
    CompactCapability::PushExport,
    CompactCapability::EvidenceBlocks,
    CompactCapability::WorkSummaries,
];

const V4_COMPACT_CAPABILITIES: &[CompactCapability] = &[
    CompactCapability::BatchAdmission,
    CompactCapability::ObservationHistory,
    CompactCapability::TurnHistory,
    CompactCapability::WorkerHistory,
    CompactCapability::SessionRoster,
    CompactCapability::UsageProjection,
    CompactCapability::TelemetryAdmission,
    CompactCapability::PushExport,
    CompactCapability::EvidenceBlocks,
    CompactCapability::WorkSummaries,
    CompactCapability::ExactEvidenceLocators,
];

const FORMAT_V3: i64 = 3;
const FORMAT_V4: i64 = 4;
const FORMAT_V5: i64 = 5;
const ROLLUP_LIFECYCLE_OPT_IN_KEY: &str = "e06.rollup_lifecycle_opt_in";

const FORMAT_KEY: &str = "storage_format";
const VERSION_KEY: &str = "storage_format_version";
const TARGET_VERSION_KEY: &str = "storage_schema_version";
const AUXILIARY_TABLES: &[&str] = &[
    "agenturm_content_grants",
    "agenturm_eval_outcomes",
    "agenturm_eval_details",
    "agenturm_eval_detail_admissions",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitializationStage {
    C05Schema,
    C06Indexes,
    C09AuxiliarySchema,
    CandidateIdentity,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum CandidateError {
    Initialization { stage: &'static str, detail: String },
    InjectedInitializationFailure(&'static str),
    WriterLease(String),
    SchemaMismatch(&'static str),
}

impl Display for CandidateError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Initialization { stage, detail } => {
                write!(
                    formatter,
                    "candidate initialization failed at {stage}: {detail}"
                )
            }
            Self::InjectedInitializationFailure(stage) => {
                write!(
                    formatter,
                    "injected candidate initialization failure after {stage}"
                )
            }
            Self::WriterLease(detail) => {
                write!(formatter, "candidate writer lease failed: {detail}")
            }
            Self::SchemaMismatch(detail) => {
                write!(formatter, "compact store schema mismatch: {detail}")
            }
        }
    }
}

impl std::error::Error for CandidateError {}

/// An owned explicit compact store with one SQLite connection. Disk-backed
/// instances retain a writer lease for the connection's entire lifetime.
///
/// Use [`CompactStore::create_fresh`] for a new file and
/// [`CompactStore::open_existing`] only for an already-initialized compact
/// file. Ordinary `Store` open paths dispatch schema-36 compact files through
/// the same shape validation and read implementation.
pub struct CompactStore {
    connection: Connection,
    format_contract_version: i64,
    /// Explicit non-advertised opt-in for the E06 rollup lifecycle. It is only
    /// available on an empty fresh v3+ store so pre-existing histories cannot
    /// silently report incomplete rollup totals.
    rollup_lifecycle_enabled: bool,
    created_fresh: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    writer_lease: Option<WriterLease>,
}

pub(crate) enum ExactEvidenceReadV4 {
    Unavailable,
    Stale,
    Archived(crate::evidence_envelope::EvidenceEnvelopeV4),
}

pub(crate) struct EvidenceArchiveInputV4 {
    pub(crate) owner: EvidenceOwner,
    pub(crate) locator: evidence_locator::ObservationLocator,
    pub(crate) payload: Vec<u8>,
}

#[cfg(test)]
pub(crate) type SyntheticCandidateFixture = CompactStore;

impl CompactStore {
    /// Creates a new compact schema-36 database at a path that does not exist.
    /// Existing files, including schema-35 Agenturm stores, are never opened
    /// for writing or converted by this operation.
    pub fn create_fresh(path: impl AsRef<Path>) -> Result<Self> {
        Self::create_new_disk_inner(
            path.as_ref(),
            None,
            None,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
        )
        .map_err(map_candidate_error)
    }

    /// Creates a new schema-36 compact file with the exact fresh-only format-v3
    /// inventory. This does not change `create_fresh`'s existing format-v2
    /// behavior or participate in legacy `Store::open`.
    pub fn create_fresh_v3(path: impl AsRef<Path>) -> Result<Self> {
        Self::create_new_disk_inner(path.as_ref(), None, None, FORMAT_V3)
            .map_err(map_candidate_error)
    }

    /// Creates a new schema-36 compact file with the exact fresh-only format-v4
    /// inventory. Existing formats are not migrated or relabeled.
    pub fn create_fresh_v4(path: impl AsRef<Path>) -> Result<Self> {
        Self::create_new_disk_inner(path.as_ref(), None, None, FORMAT_V4)
            .map_err(map_candidate_error)
    }

    /// Creates a new schema-36 compact database with the exact fresh-only
    /// format-v5 inventory. V5 adds the four approved metadata grant kinds and
    /// the ordered V5 active-locator index used by bounded exact reads; existing
    /// v4 files are never migrated or relabeled.
    pub fn create_fresh_v5(path: impl AsRef<Path>) -> Result<Self> {
        Self::create_new_disk_inner(path.as_ref(), None, None, FORMAT_V5)
            .map_err(map_candidate_error)
    }

    /// Opens an existing compact schema-36 database after read-only preflight
    /// and exact-shape validation. This is not a migration or format detector
    /// for legacy `Store::open`.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_existing_inner(path.as_ref()).map_err(map_candidate_error)
    }

    /// Returns the compact API's supported capability surface.
    ///
    /// This associated function retains the C24 source-compatible signature
    /// and format-v1 capability semantics. Use [`Self::available_capabilities`]
    /// to inspect the capabilities available to a particular opened file.
    pub fn supported_capabilities() -> &'static [CompactCapability] {
        SUPPORTED_COMPACT_CAPABILITIES
    }

    /// Returns the capabilities admitted by this file's exact compact format
    /// version.
    pub fn available_capabilities(&self) -> &'static [CompactCapability] {
        match self.format_contract_version {
            FORMAT_V5 | FORMAT_V4 => V4_COMPACT_CAPABILITIES,
            FORMAT_V3 => V3_COMPACT_CAPABILITIES,
            version if version == COMPACT_SCHEMA36_CONTRACT.format_contract_version => {
                V2_COMPACT_CAPABILITIES
            }
            _ => V1_COMPACT_CAPABILITIES,
        }
    }

    /// Checks a capability before runtime composition. Unsupported paths are
    /// reported explicitly rather than routed through the legacy V1 store.
    pub fn require_capability(&self, capability: CompactCapability) -> Result<()> {
        if self.available_capabilities().contains(&capability) {
            Ok(())
        } else {
            Err(StoreError::UnsupportedCompactCapability(capability.label()))
        }
    }

    /// Creates or renews the exact source-content grant used by the D02
    /// evidence-block facade. The grant remains bound to its fingerprint and
    /// is not a general Store grant token.
    pub fn grant_evidence_content(
        &mut self,
        scope: &ContentGrantScope,
    ) -> Result<crate::CompactContentGrant> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_projections::grant_content(&self.connection, scope)
    }

    /// Revokes the grant for exactly this source-content scope. Other
    /// providers, content kinds, and source fingerprints are unaffected.
    pub fn revoke_evidence_content(&mut self, scope: &ContentGrantScope) -> Result<bool> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_projections::revoke_bound_content(&self.connection, scope)
    }

    /// Creates or renews an exact metadata-only grant. This additive API is
    /// available only on a fresh compact-V5 candidate; V4 and earlier formats
    /// keep their exact original grant contract.
    ///
    /// The candidate-only MetadataGrant -> HistoryCompactionGrant bridge
    /// revalidates this exact enabled row and fails closed on mismatch; it is
    /// qualified by the D08R grant-authority tests and is not yet an
    /// operational archive-activation API.
    pub fn grant_evidence_metadata(&mut self, scope: &MetadataGrantScope) -> Result<MetadataGrant> {
        self.require_metadata_grant_format()?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_projections::grant_metadata(&self.connection, scope)
    }

    /// Revokes exactly the named compact-V5 metadata grant binding. The
    /// candidate-only history-compaction authority bridge revalidates the
    /// persisted state and fails closed after revocation.
    pub fn revoke_evidence_metadata(&mut self, scope: &MetadataGrantScope) -> Result<bool> {
        self.require_metadata_grant_format()?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_projections::revoke_bound_metadata(&self.connection, scope)
    }

    fn require_metadata_grant_format(&self) -> Result<()> {
        if self.format_contract_version == FORMAT_V5 {
            Ok(())
        } else {
            Err(StoreError::UnsupportedCompactCapability(
                "metadata grants require compact format v5",
            ))
        }
    }

    /// Archives bounded evidence records after checking the exact current
    /// grant in the same writer transaction as the D02 insert. Every record
    /// must match the granted source and grant-derived access domain.
    pub fn archive_evidence_records(
        &mut self,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        records: &[EvidenceRecord],
        archived_at_unix_ns: u64,
    ) -> Result<EvidenceArchiveReport> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        if self.format_contract_version >= FORMAT_V4 {
            return Err(StoreError::UnsupportedCompactCapability(
                "unlocated evidence archival is disabled for format v4",
            ));
        }
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        let (_, watermark) = v2_projections::resolve_snapshot(&transaction, None)?;
        let watermark = u64::try_from(watermark)
            .map_err(|_| StoreError::Invalid("evidence snapshot watermark is out of range"))?;
        for record in records {
            validate_evidence_owner_for_grant(scope, grant, &record.owner)?;
            validate_evidence_owner_in_history(&transaction, &record.owner, watermark)?;
        }
        let report = evidence_blocks::archive_evidence_records_in(
            &transaction,
            records,
            archived_at_unix_ns,
        )
        .map_err(map_evidence_error)?;
        transaction.commit()?;
        Ok(report)
    }

    /// Atomically wraps admitted v4 payloads, archives them, and updates their
    /// locator block/slot pointers using D02's exact input assignments.
    pub(crate) fn archive_v4_evidence_records(
        &mut self,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        inputs: &[EvidenceArchiveInputV4],
        archived_at_unix_ns: u64,
    ) -> Result<EvidenceArchiveReport> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        if self.format_contract_version < FORMAT_V4 {
            return Err(StoreError::UnsupportedCompactCapability(
                "v4 exact evidence archival",
            ));
        }
        if inputs.len() > evidence_blocks::MAX_ARCHIVE_INPUT_RECORDS {
            return Err(map_evidence_error(
                EvidenceBlockError::TooManyInputRecords {
                    count: inputs.len(),
                    limit: evidence_blocks::MAX_ARCHIVE_INPUT_RECORDS,
                },
            ));
        }
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        let mut records = Vec::with_capacity(inputs.len());
        let mut encoded_envelopes = Vec::with_capacity(inputs.len());
        for input in inputs {
            validate_evidence_owner_for_grant(scope, grant, &input.owner)?;
            let source_key = v2_identity::lookup_source(&transaction, input.owner.source_id())
                .map_err(|error| StoreError::CompactStore(error.to_string()))?
                .ok_or_else(|| {
                    StoreError::CompactStore("v4 archive source has no admitted key".to_owned())
                })?;
            if source_key.sql_value() != input.locator.source_key
                || input.owner.session_id() != input.locator.session_id.as_deref()
            {
                return Err(StoreError::Invalid(
                    "v4 archive owner differs from its observation locator",
                ));
            }
            let stored = evidence_locator::lookup_locator_in(
                &transaction,
                source_key.sql_value(),
                input.owner.session_id(),
                &input.locator.event_id,
                input.locator.revision,
                None,
                input.locator.worker_id.as_deref(),
                input.locator.turn_id.as_deref(),
            )
            .map_err(|error| StoreError::CompactStore(error.to_string()))?
            .ok_or_else(|| {
                StoreError::CompactStore("v4 archive locator is not admitted".to_owned())
            })?;
            if stored != input.locator
                || !matches!(stored.state, evidence_locator::LocatorState::Hot)
            {
                return Err(StoreError::Invalid(
                    "v4 archive requires the exact current hot locator",
                ));
            }
            let envelope = crate::evidence_envelope::EvidenceEnvelopeV4 {
                history_sequence: input.locator.history_sequence,
                observed_at_unix_ns: input.locator.observed_at_unix_ns,
                event_id: input.locator.event_id.clone(),
                revision: input.locator.revision,
                event_digest: input.locator.event_digest,
                worker_id: input.locator.worker_id.clone(),
                turn_id: input.locator.turn_id.clone(),
                operation_id: input.locator.operation_id.clone(),
                payload: input.payload.clone(),
            };
            let encoded = envelope
                .encode()
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            records.push(EvidenceRecord::new(
                input.owner.clone(),
                input.locator.observed_at_unix_ns,
                encoded.clone(),
            ));
            encoded_envelopes.push(encoded);
        }
        let archived = evidence_blocks::archive_evidence_records_with_assignments_in(
            &transaction,
            &records,
            archived_at_unix_ns,
        )
        .map_err(map_evidence_error)?;
        for assignment in &archived.assignments {
            let input = inputs.get(assignment.input_index).ok_or_else(|| {
                StoreError::CompactStore("D02 returned an invalid input assignment".to_owned())
            })?;
            let encoded = encoded_envelopes
                .get(assignment.input_index)
                .ok_or_else(|| {
                    StoreError::CompactStore("D02 assignment has no envelope bytes".to_owned())
                })?;
            evidence_locator::set_locator_archive_in(
                &transaction,
                input.locator.source_key,
                &input.locator.event_id,
                input.locator.revision,
                input.locator.history_sequence,
                input.locator.event_digest,
                assignment.block_id,
                u8::try_from(assignment.slot).map_err(|_| {
                    StoreError::CompactStore("D02 locator slot is out of range".to_owned())
                })?,
                encoded,
            )
            .map_err(|error| StoreError::CompactStore(error.to_string()))?;
        }
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        transaction.commit()?;
        Ok(archived.report)
    }

    /// Reads exact-owner evidence only after validating the current grant,
    /// requested snapshot, and caller-authorized session set in one stable read
    /// transaction. The set must come from the host's authorized query, not
    /// adapter input. D02 blocks do not carry a history watermark, so this is a
    /// disclosure fence rather than an as-of-snapshot archive query.
    pub fn read_evidence_blocks(
        &self,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        owner: &EvidenceOwner,
        authorized_sessions: &std::collections::BTreeSet<String>,
        limit: usize,
        snapshot: Option<ReadSnapshot>,
    ) -> Result<Vec<StoredEvidenceBlock>> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        self.verify_private_telemetry_storage()?;
        validate_evidence_owner_for_grant(scope, grant, owner)?;

        // Serialize disclosure against revocation/rebinding on SQLite's
        // writer lock. A deferred read could keep seeing its old WAL snapshot
        // while a revocation committed on another connection.
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(StoreError::Sqlite)?;
        let (resolved_snapshot, _) = v2_projections::resolve_snapshot(&transaction, snapshot)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        if owner
            .session_id()
            .is_some_and(|session_id| !authorized_sessions.contains(session_id))
        {
            return Err(StoreError::Invalid(
                "evidence owner session is outside the authorized query",
            ));
        }
        validate_evidence_owner_in_history(&transaction, owner, resolved_snapshot.watermark())?;
        let blocks = evidence_blocks::read_evidence_blocks_in(&transaction, owner, limit)
            .map_err(map_evidence_error)?;
        // Keep the grant check immediately adjacent to the disclosure boundary.
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        transaction.commit()?;
        Ok(blocks)
    }

    /// Resolves one exact v4 event revision at the receipt watermark in the
    /// requested snapshot. Scope and grant checks are completed before the D02
    /// block reader can decompress any record.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read_archived_evidence_revision_v4(
        &self,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        owner: &EvidenceOwner,
        authorized_sessions: &std::collections::BTreeSet<String>,
        event_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        snapshot: Option<ReadSnapshot>,
    ) -> Result<ExactEvidenceReadV4> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        if self.format_contract_version < FORMAT_V4 {
            return Err(StoreError::UnsupportedCompactCapability(
                "v4 exact archived evidence",
            ));
        }
        self.verify_private_telemetry_storage()?;
        validate_evidence_owner_for_grant(scope, grant, owner)?;
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(StoreError::Sqlite)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        if owner
            .session_id()
            .is_some_and(|session_id| !authorized_sessions.contains(session_id))
        {
            return Err(StoreError::Invalid(
                "evidence owner session is outside the authorized query",
            ));
        }
        let (_, watermark) = v2_projections::resolve_snapshot(&transaction, snapshot)?;
        let receipt_watermark = u64::try_from(watermark)
            .map_err(|_| StoreError::Invalid("snapshot watermark is out of range"))?;
        validate_evidence_owner_in_history(&transaction, owner, receipt_watermark)?;
        let source_key = v2_identity::lookup_source(&transaction, owner.source_id())
            .map_err(|error| StoreError::CompactStore(error.to_string()))?;
        let Some(source_key) = source_key else {
            transaction.commit()?;
            return Ok(ExactEvidenceReadV4::Unavailable);
        };
        let locator = evidence_locator::latest_locator_in(
            &transaction,
            source_key.sql_value(),
            owner.session_id(),
            event_id,
            receipt_watermark,
            worker_id,
            turn_id,
        )
        .map_err(|error| StoreError::CompactStore(error.to_string()))?;
        let Some(locator) = locator else {
            transaction.commit()?;
            return Ok(ExactEvidenceReadV4::Unavailable);
        };
        let result = match &locator.state {
            evidence_locator::LocatorState::Retired => ExactEvidenceReadV4::Stale,
            evidence_locator::LocatorState::Hot => ExactEvidenceReadV4::Unavailable,
            evidence_locator::LocatorState::Archive {
                block_id,
                record_ordinal,
                ..
            } => {
                evidence_locator::validate_archive_scope_in(
                    &transaction,
                    &locator,
                    owner.source_id(),
                    owner.session_id(),
                    owner.access_domain(),
                )
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                let block =
                    evidence_blocks::read_evidence_block_by_id_in(&transaction, owner, *block_id)
                        .map_err(map_evidence_error)?;
                let encoded = block
                    .records
                    .get(usize::from(*record_ordinal))
                    .ok_or_else(|| {
                        StoreError::CompactStore(
                            "v4 locator record ordinal is outside its block".to_owned(),
                        )
                    })?;
                evidence_locator::verify_archived_envelope_bytes(&locator, encoded)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                let envelope = crate::evidence_envelope::EvidenceEnvelopeV4::decode(encoded)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                if envelope.event_id != locator.event_id
                    || envelope.revision != locator.revision
                    || envelope.history_sequence != locator.history_sequence
                    || envelope.event_digest != locator.event_digest
                {
                    return Err(StoreError::CompactStore(
                        "decoded v4 envelope identity differs from its locator".to_owned(),
                    ));
                }
                evidence_locator::verify_envelope_metadata(
                    &locator,
                    envelope.operation_id.as_deref(),
                    envelope.observed_at_unix_ns,
                    envelope.worker_id.as_deref(),
                    envelope.turn_id.as_deref(),
                )
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                ExactEvidenceReadV4::Archived(envelope)
            }
        };
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        transaction.commit()?;
        Ok(result)
    }

    /// Reports bounded accounting for one exact authorized evidence owner.
    /// Stored-byte totals come from SQLite's BLOB lengths without reading
    /// private payloads into memory.
    pub fn evidence_size_accounting(
        &self,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        owner: &EvidenceOwner,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<crate::EvidenceSizeAccounting> {
        self.require_capability(CompactCapability::EvidenceBlocks)?;
        self.verify_private_telemetry_storage()?;
        validate_evidence_owner_for_grant(scope, grant, owner)?;
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(StoreError::Sqlite)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        if owner
            .session_id()
            .is_some_and(|session_id| !authorized_sessions.contains(session_id))
        {
            return Err(StoreError::Invalid(
                "evidence owner session is outside the authorized query",
            ));
        }
        let (snapshot, _) = v2_projections::resolve_snapshot(&transaction, None)?;
        validate_evidence_owner_in_history(&transaction, owner, snapshot.watermark())?;
        let accounting = evidence_blocks::evidence_size_accounting(&transaction, owner)
            .map_err(map_evidence_error)?;
        v2_projections::verify_content_grant(&transaction, scope, grant)?;
        transaction.commit()?;
        Ok(accounting)
    }

    /// Atomically applies a batch of trusted, typed work-summary updates.
    /// Every cited fact is checked against admitted source/session/event
    /// identity and history at the update's pinned snapshot before storage.
    pub fn apply_work_summary_updates(
        &mut self,
        updates: &[crate::WorkSummaryUpdate],
    ) -> Result<()> {
        self.require_capability(CompactCapability::WorkSummaries)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for update in updates {
            if let crate::WorkSummaryUpdate::Upsert(summary) = update {
                let Some(snapshot) = summary.scope.snapshot_id else {
                    return Err(StoreError::Invalid(
                        "compact work summaries require a pinned snapshot",
                    ));
                };
                let (_, watermark) =
                    v2_projections::resolve_snapshot(&transaction, Some(snapshot))?;
                work_summary::validate_summary_fact_refs_in(&transaction, summary, watermark)
                    .map_err(map_work_summary_error)?;
            }
            work_summary::apply_summary_update_in(&transaction, update)
                .map_err(map_work_summary_error)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Projects one bounded, restartable page of historical scopes into
    /// current work summaries. Until every captured scope has been visited,
    /// current reads remain unavailable rather than exposing partial history.
    pub fn backfill_work_summaries(
        &mut self,
        scope_budget: usize,
    ) -> Result<crate::WorkSummaryBackfillProgress> {
        self.require_capability(CompactCapability::WorkSummaries)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let progress = work_summary::backfill_work_summaries_in(&transaction, scope_budget)
            .map_err(map_work_summary_error)?;
        transaction.commit()?;
        Ok(progress)
    }

    /// Re-evaluates one bounded, restartable page of current work summaries
    /// inside one writer transaction against retention and surviving admitted
    /// facts. Expired or superseded facts cannot survive a recheck even when no
    /// new history arrived.
    pub fn recheck_work_summaries(
        &mut self,
        scope_budget: usize,
    ) -> Result<crate::WorkSummaryRecheckProgress> {
        self.require_capability(CompactCapability::WorkSummaries)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (_, history_watermark) = v2_projections::resolve_snapshot(&transaction, None)?;
        let progress =
            work_summary::recheck_work_summaries_in(&transaction, history_watermark, scope_budget)
                .map_err(map_work_summary_error)?;
        transaction.commit()?;
        Ok(progress)
    }

    /// Reads one pinned work-summary scope after checking the caller's source
    /// allowlist and resolving the requested snapshot inside one stable read
    /// transaction. Exact pinned rows are validated for surviving facts; when
    /// absent, the guarded historical fallback may return an older pinned
    /// summary only if the exact scope stayed unchanged. Current summaries are
    /// never substituted for a pinned historical request.
    pub fn query_work_summaries(
        &self,
        query: &crate::WorkSummaryQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
        snapshot: ReadSnapshot,
    ) -> Result<crate::WorkSummaryPage> {
        self.require_capability(CompactCapability::WorkSummaries)?;
        if !allowed_sources.contains(&query.source_id) {
            return Err(StoreError::Invalid(
                "work-summary source is outside the authorized query",
            ));
        }
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(StoreError::Sqlite)?;
        let (resolved, history_watermark) =
            v2_projections::resolve_snapshot(&transaction, Some(snapshot))?;
        let exact = work_summary::query_work_summaries_in(&transaction, query, resolved)
            .map_err(map_work_summary_error)?;
        let page = if exact.history_watermark.is_some() {
            if exact.summaries.first().is_some_and(|summary| {
                !work_summary::pinned_work_summary_survives_in(
                    &transaction,
                    summary,
                    history_watermark,
                )
                .unwrap_or(false)
            }) {
                work_summary::unknown_work_summary_page(resolved)
            } else {
                exact
            }
        } else {
            let fallback =
                work_summary::query_work_summaries_at_or_before_in(&transaction, query, resolved)
                    .map_err(map_work_summary_error)?;
            if fallback.summaries.first().is_some_and(|summary| {
                !work_summary::pinned_work_summary_survives_in(
                    &transaction,
                    summary,
                    history_watermark,
                )
                .unwrap_or(false)
            }) {
                work_summary::unknown_work_summary_page(resolved)
            } else {
                fallback
            }
        };
        transaction.commit()?;
        Ok(page)
    }

    /// Reads one exact scope of current incremental work summaries after
    /// checking authorization and readiness. Until bounded backfill completes
    /// for pre-existing history, current reads fail closed as unavailable.
    /// Every cited fact is rechecked against retention and newer revisions
    /// inside the same read transaction.
    pub fn query_current_work_summaries(
        &self,
        query: &crate::WorkSummaryQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
    ) -> Result<crate::WorkSummaryPage> {
        self.require_capability(CompactCapability::WorkSummaries)?;
        if !allowed_sources.contains(&query.source_id) {
            return Err(StoreError::Invalid(
                "work-summary source is outside the authorized query",
            ));
        }
        self.verify_private_telemetry_storage()?;
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(StoreError::Sqlite)?;
        let (current, history_watermark) = v2_projections::resolve_snapshot(&transaction, None)?;
        let page = work_summary::query_current_work_summaries_in(
            &transaction,
            query,
            current,
            history_watermark,
        )
        .map_err(map_work_summary_error)?;
        transaction.commit()?;
        Ok(page)
    }

    /// Validates the exact compact schema and SQLite structure. Format v3 also
    /// scans D06 replay frames, their SQL-visible latest-revision projection,
    /// and D02 evidence block frames in a stable read transaction. Formats v4
    /// and v5 verify archived locators and decode every archived evidence frame
    /// against its locator. This is not a whole-store logical check: E05/E06
    /// payloads are not covered. Ordinary open and replay lookups do not run
    /// the source-wide scan.
    pub fn check_integrity(&self) -> Result<()> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(StoreError::Sqlite)?;
        // Start the read transaction before shape validation so the inventory,
        // structural check and logical replay scan share one SQLite snapshot.
        self.validate_shape().map_err(map_candidate_error)?;
        let structural = {
            let mut statement = transaction.prepare("PRAGMA integrity_check")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if structural.as_slice() != ["ok"] {
            return Err(StoreError::CompactStore(format!(
                "SQLite integrity check failed: {}",
                structural.join("; ")
            )));
        }
        if self.format_contract_version >= FORMAT_V3 {
            v3_integrity::validate_replay_index_in(&transaction)
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            if self.format_contract_version == FORMAT_V3 {
                v3_integrity::validate_evidence_blocks_in(&transaction)
                    .map_err(map_evidence_error)?;
            }
        }
        if self.format_contract_version >= FORMAT_V4 {
            if self.format_contract_version >= FORMAT_V5 {
                evidence_locator::validate_source_integrity_v5_in(&transaction)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            } else {
                evidence_locator::validate_source_integrity_in(&transaction)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            }
            // Shared archived-envelope verification accepts the exact format-v4
            // or exact combined format-v5 locator schema and decodes every
            // archived frame against its locator, so V5 archive data is checked
            // rather than rejected by the strict V4 locator validator.
            Self::validate_v4_archived_envelopes_in(&transaction)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Validates one-to-one agreement between all v4 D02 block records and
    /// archived locator slots. Memory is bounded to one D02 block and its
    /// maximum 128 locator rows at a time.
    fn validate_v4_archived_envelopes_in(transaction: &Transaction<'_>) -> Result<()> {
        let block_count: i64 =
            transaction.query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
                row.get(0)
            })?;
        let located_block_count: i64 = transaction.query_row(
            "SELECT COUNT(DISTINCT block_id)
             FROM agenturm_v4_observation_locators
             WHERE state = 'archive'",
            [],
            |row| row.get(0),
        )?;
        if block_count != located_block_count {
            return Err(StoreError::CompactStore(
                "v4 evidence blocks and locator-backed blocks are not one-to-one".to_owned(),
            ));
        }

        let mut block_ids = transaction.prepare(
            "SELECT DISTINCT block_id
             FROM agenturm_v4_observation_locators
             WHERE state = 'archive'
             ORDER BY block_id",
        )?;
        let mut rows = block_ids.query([])?;
        while let Some(row) = rows.next()? {
            let block_id: i64 = row.get(0)?;
            let locators = evidence_locator::archived_locators_for_block_in(transaction, block_id)
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            let (source_id, session_id, access_domain, record_count): (
                String,
                Option<String>,
                String,
                i64,
            ) = transaction.query_row(
                "SELECT source_id, session_id, access_domain, record_count
                 FROM agenturm_evidence_blocks
                 WHERE block_id = ?1",
                [block_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            let owner = EvidenceOwner::new(source_id, session_id, access_domain)
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            if record_count != i64::try_from(locators.len()).unwrap_or(i64::MAX) {
                return Err(StoreError::CompactStore(
                    "v4 locator count does not match the D02 block record count".to_owned(),
                ));
            }
            let block =
                evidence_blocks::read_evidence_block_by_id_in(transaction, &owner, block_id)
                    .map_err(map_evidence_error)?;
            for locator in locators {
                let evidence_locator::LocatorState::Archive {
                    block_id: locator_block_id,
                    record_ordinal,
                    ..
                } = &locator.state
                else {
                    return Err(StoreError::CompactStore(
                        "v4 archive query returned a non-archived locator".to_owned(),
                    ));
                };
                if *locator_block_id != block_id {
                    return Err(StoreError::CompactStore(
                        "v4 locator points at a different block".to_owned(),
                    ));
                }
                let encoded = block
                    .records
                    .get(usize::from(*record_ordinal))
                    .ok_or_else(|| {
                        StoreError::CompactStore(
                            "v4 locator ordinal is outside its decoded block".to_owned(),
                        )
                    })?;
                evidence_locator::verify_archived_envelope_bytes(&locator, encoded)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                let envelope = crate::evidence_envelope::EvidenceEnvelopeV4::decode(encoded)
                    .map_err(|error| StoreError::CompactStore(error.to_string()))?;
                if envelope.event_id != locator.event_id
                    || envelope.revision != locator.revision
                    || envelope.history_sequence != locator.history_sequence
                    || envelope.event_digest != locator.event_digest
                    || locator.session_id.as_deref() != owner.session_id()
                {
                    return Err(StoreError::CompactStore(
                        "decoded v4 envelope identity differs from its locator or owner".to_owned(),
                    ));
                }
                evidence_locator::verify_envelope_metadata(
                    &locator,
                    envelope.operation_id.as_deref(),
                    envelope.observed_at_unix_ns,
                    envelope.worker_id.as_deref(),
                    envelope.turn_id.as_deref(),
                )
                .map_err(|error| StoreError::CompactStore(error.to_string()))?;
            }
        }
        Ok(())
    }

    /// Reads the newest bounded durable observation page in chronological
    /// order.
    pub fn observation_page(&self, limit: usize) -> Result<ObservationPage> {
        self.query_observations(&ObservationQuery::latest(limit))
    }

    /// In-memory composition is test-only; production callers must opt in to
    /// the durable fresh-file lifecycle.
    #[cfg(test)]
    pub(crate) fn create() -> std::result::Result<Self, CandidateError> {
        Self::create_inner(None)
    }

    #[cfg(test)]
    fn create_inner(
        fail_after: Option<InitializationStage>,
    ) -> std::result::Result<Self, CandidateError> {
        let connection = Connection::open_in_memory()
            .map_err(|error| initialization_error("open synthetic database", error))?;

        Self::initialize_connection(
            connection,
            fail_after,
            false,
            None,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
        )
    }

    /// Opens only a newly reserved file. The disk qualification runner passes a
    /// path inside its newly-created synthetic output directory; an existing
    /// file, symlink, database, or operator archive is refused by `create_new`.
    #[cfg(test)]
    pub(crate) fn create_new_disk(path: &Path) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(
            path,
            None,
            None,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
        )
    }

    /// Creates a fresh candidate with a diagnostic page size before WAL or
    /// schema initialization. Only the C10 test runner uses this sensitivity
    /// hook.
    #[cfg(test)]
    pub(crate) fn create_new_disk_with_page_size(
        path: &Path,
        page_size: u32,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(
            path,
            Some(page_size),
            None,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
        )
    }

    #[cfg(test)]
    fn create_new_disk_failing_after(
        path: &Path,
        stage: InitializationStage,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_new_disk_inner(
            path,
            None,
            Some(stage),
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
        )
    }

    fn create_new_disk_inner(
        path: &Path,
        page_size: Option<u32>,
        fail_after: Option<InitializationStage>,
        format_contract_version: i64,
    ) -> std::result::Result<Self, CandidateError> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (path, page_size, fail_after, format_contract_version);
            return Err(CandidateError::Initialization {
                stage: "compact writer lease",
                detail: "disk compact stores require the supported Linux/macOS writer lease"
                    .to_owned(),
            });
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let path = absolute_database_path(path)?;
            reject_existing_database_sidecars(&path)?;
            // Keep the reservation FD open across lease acquisition and SQLite
            // open. It is the identity anchor if another process replaces the
            // pathname in either gap.
            let reservation = reserve_new_candidate_file(&path)?;

            let mut writer_lease = match WriterLease::acquire(&path) {
                Ok(lease) => Some(lease),
                Err(error) => {
                    // A contending writer may already own the reserved inode.
                    // Never unlink it in that case; other failures clean up only
                    // when the pathname still names our held reservation.
                    cleanup_after_lease_acquisition_failure(&path, &reservation, &error);
                    return Err(CandidateError::WriterLease(error.to_string()));
                }
            };

            if let Err(error) = verify_fresh_reservation(
                &path,
                &reservation,
                writer_lease.as_ref().expect("new candidate lease"),
            ) {
                drop(writer_lease);
                return Err(error);
            }
            let opened = open_new_candidate_connection(
                &path,
                &reservation,
                writer_lease.as_ref().expect("new candidate lease"),
            );

            let initialized = opened.and_then(|connection| {
                verify_reserved_identity(
                    &path,
                    &reservation,
                    writer_lease.as_ref().expect("new candidate lease"),
                )?;
                Self::initialize_connection(
                    connection,
                    fail_after,
                    true,
                    page_size,
                    format_contract_version,
                )
            });
            match initialized {
                Ok(mut candidate) => {
                    if let Err(error) = verify_reserved_identity(
                        &path,
                        &reservation,
                        writer_lease.as_ref().expect("new candidate lease"),
                    ) {
                        drop(candidate);
                        cleanup_failed_creation(
                            &path,
                            &reservation,
                            writer_lease.as_ref().expect("new candidate lease"),
                        );
                        drop(writer_lease);
                        return Err(error);
                    }
                    candidate.writer_lease = writer_lease.take();
                    Ok(candidate)
                }
                Err(error) => {
                    cleanup_failed_creation(
                        &path,
                        &reservation,
                        writer_lease.as_ref().expect("new candidate lease"),
                    );
                    drop(writer_lease);
                    Err(error)
                }
            }
        }
    }

    /// Opens an existing disk candidate only after read-only preflight and
    /// exact compact-shape validation. This operation never initializes or
    /// migrates an input database. Disk access fails closed on platforms
    /// without the writer-lease implementation.
    fn open_existing_inner(path: &Path) -> std::result::Result<Self, CandidateError> {
        Self::open_existing_inner_with_validation(
            path,
            preflight_existing_candidate,
            validate_candidate_shape,
        )
    }

    #[cfg(test)]
    fn open_existing_hybrid_c10_for_test(path: &Path) -> std::result::Result<Self, CandidateError> {
        Self::open_existing_inner_with_validation(
            path,
            preflight_hybrid_c10_candidate_for_test,
            validate_hybrid_c10_shape_for_test,
        )
    }

    fn open_existing_inner_with_validation(
        path: &Path,
        preflight: fn(&Path) -> std::result::Result<(), CandidateError>,
        validate_shape: fn(&Connection) -> std::result::Result<i64, CandidateError>,
    ) -> std::result::Result<Self, CandidateError> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (path, preflight, validate_shape);
            return Err(CandidateError::Initialization {
                stage: "compact writer lease",
                detail: "disk compact stores require the supported Linux/macOS writer lease"
                    .to_owned(),
            });
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let path = absolute_database_path(path)?;
            preflight(&path)?;

            let writer_lease = WriterLease::acquire(&path)
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
            writer_lease
                .verify_admission()
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;

            let connection = open_leased_candidate_connection(&writer_lease)?;

            let format_contract_version = {
                let transaction = connection.unchecked_transaction().map_err(|error| {
                    initialization_error("validate reopened compact candidate", error)
                })?;
                let format_contract_version = validate_shape(&transaction)?;
                transaction.commit().map_err(|error| {
                    initialization_error("finish compact candidate validation", error)
                })?;
                format_contract_version
            };
            configure_reopened_candidate_connection(&connection)?;

            writer_lease
                .verify_admission()
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;

            let rollup_lifecycle_enabled =
                metadata_value(&connection, ROLLUP_LIFECYCLE_OPT_IN_KEY)?.as_deref() == Some("1");
            Ok(Self {
                connection,
                format_contract_version,
                rollup_lifecycle_enabled,
                created_fresh: false,
                writer_lease: Some(writer_lease),
            })
        }
    }

    #[cfg(test)]
    pub(crate) fn open_existing_disk(path: &Path) -> std::result::Result<Self, CandidateError> {
        Self::open_existing_inner(path)
    }

    #[cfg(test)]
    pub(crate) fn open_hybrid_c10_for_test(
        path: &Path,
    ) -> std::result::Result<Self, CandidateError> {
        Self::open_existing_hybrid_c10_for_test(path)
    }

    fn initialize_connection(
        connection: Connection,
        fail_after: Option<InitializationStage>,
        disk_backed: bool,
        page_size: Option<u32>,
        format_contract_version: i64,
    ) -> std::result::Result<Self, CandidateError> {
        if let Some(page_size) = page_size {
            connection
                .pragma_update(None, "page_size", i64::from(page_size))
                .map_err(|error| initialization_error("configure compact page size", error))?;
            let actual: i64 = connection
                .pragma_query_value(None, "page_size", |row| row.get(0))
                .map_err(|error| initialization_error("read compact page size", error))?;
            if actual != i64::from(page_size) {
                return Err(CandidateError::Initialization {
                    stage: "configure compact page size",
                    detail: format!("SQLite selected page size {actual}, expected {page_size}"),
                });
            }
        }
        if disk_backed {
            configure_retention_neutral_journal(&connection)?;
        }
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(|error| initialization_error("configure compact database", error))?;
        connection
            .pragma_update(
                None,
                "user_version",
                COMPACT_SCHEMA36_CONTRACT.target_schema_version,
            )
            .map_err(|error| initialization_error("configure compact schema version", error))?;
        connection
            .pragma_update(None, "application_id", 0)
            .map_err(|error| initialization_error("configure compact identity", error))?;

        v2_admission::create_schema(&connection)
            .map_err(|error| initialization_error("C05 schema", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C05Schema)?;

        v2_indexes::install_indexes(&connection)
            .map_err(|error| initialization_error("C06 indexes", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C06Indexes)?;

        v2_projections::install_projection_schema(&connection)
            .map_err(|error| initialization_error("C09 auxiliary schema", error))?;
        if format_contract_version >= FORMAT_V3 {
            for fragment in format_v3_schema_fragments() {
                connection
                    .execute_batch(fragment)
                    .map_err(|error| initialization_error("compact format-v3 schema", error))?;
            }
        }
        if format_contract_version >= FORMAT_V4 {
            connection
                .execute_batch(evidence_locator::SCHEMA_FRAGMENT)
                .map_err(|error| initialization_error("compact format-v4 locator schema", error))?;
        }
        if format_contract_version >= FORMAT_V5 {
            content_grant::create_fresh_v5_schema(&connection)
                .map_err(|error| initialization_error("compact format-v5 grant schema", error))?;
            crate::v5_locator_index::install_fresh_schema(&connection)
                .map_err(|error| initialization_error("compact format-v5 locator index", error))?;
        }
        crate::initialize_history_identity(&connection)
            .map_err(|error| initialization_error("history identity", error))?;
        fail_after_if_requested(fail_after, InitializationStage::C09AuxiliarySchema)?;

        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| initialization_error("compact format marker transaction", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![FORMAT_KEY, COMPACT_SCHEMA36_CONTRACT.format_marker],
            )
            .map_err(|error| initialization_error("compact format marker", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![VERSION_KEY, format_contract_version.to_string()],
            )
            .map_err(|error| initialization_error("compact format version marker", error))?;
        transaction
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                params![
                    TARGET_VERSION_KEY,
                    COMPACT_SCHEMA36_CONTRACT.target_schema_version.to_string()
                ],
            )
            .map_err(|error| initialization_error("compact schema marker", error))?;
        if format_contract_version >= FORMAT_V3 {
            work_summary::initialize_work_summary_state_in(&transaction)
                .map_err(|error| initialization_error("work-summary backfill state", error))?;
        }
        transaction
            .commit()
            .map_err(|error| initialization_error("compact format marker commit", error))?;
        fail_after_if_requested(fail_after, InitializationStage::CandidateIdentity)?;

        validate_candidate_shape(&connection)?;
        Ok(Self {
            connection,
            format_contract_version,
            rollup_lifecycle_enabled: false,
            created_fresh: true,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            writer_lease: None,
        })
    }

    /// Admits through the real C05 transaction boundary; no V1 mirror is used.
    pub fn admit_batch(&mut self, batch: &ObservationBatch) -> Result<AdmissionOutcome> {
        self.verify_write_admission().map_err(map_candidate_error)?;
        v2_admission::admit_compact_batch_for_format(
            &mut self.connection,
            batch,
            self.format_contract_version >= COMPACT_SCHEMA36_CONTRACT.format_contract_version,
            self.format_contract_version >= FORMAT_V3,
            self.format_contract_version >= FORMAT_V4,
            self.rollup_lifecycle_enabled,
        )
        .map_err(map_admission_error)
    }

    /// Commits private input/output text bound to exact compact span
    /// observations. This requires the compact file and its sibling lease to
    /// retain the owner-only private-storage boundary.
    pub fn commit_telemetry_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
    ) -> Result<CommitOutcome> {
        self.require_capability(CompactCapability::TelemetryAdmission)?;
        self.verify_private_telemetry_storage()?;
        v2_admission::admit_compact_collection_batch_for_format(
            &mut self.connection,
            batch,
            Some(v2_admission::CompactTelemetryAdmission::Spans(
                binding, payloads,
            )),
            false,
            true,
            self.format_contract_version >= FORMAT_V3,
            self.format_contract_version >= FORMAT_V4,
            self.rollup_lifecycle_enabled,
        )
        .map_err(map_admission_error)
    }

    /// Commits scalar text bound to exact compact OTLP error-log observations.
    /// Activity logs are never admitted as private text.
    pub fn commit_telemetry_log_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryLogTextBinding,
        records: &[TelemetryPayloadRecord],
    ) -> Result<CommitOutcome> {
        self.require_capability(CompactCapability::TelemetryAdmission)?;
        self.verify_private_telemetry_storage()?;
        v2_admission::admit_compact_collection_batch_for_format(
            &mut self.connection,
            batch,
            Some(v2_admission::CompactTelemetryAdmission::Logs(
                binding, records,
            )),
            false,
            true,
            self.format_contract_version >= FORMAT_V3,
            self.format_contract_version >= FORMAT_V4,
            self.rollup_lifecycle_enabled,
        )
        .map_err(map_admission_error)
    }

    /// Commits one push export. Re-exporting events already admitted leaves the
    /// latest source cursor, receipt set, and history sequence unchanged.
    pub fn commit_push_export(&mut self, batch: &ObservationBatch) -> Result<CommitOutcome> {
        self.require_capability(CompactCapability::PushExport)?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        v2_admission::admit_compact_collection_batch_for_format(
            &mut self.connection,
            batch,
            None,
            true,
            true,
            self.format_contract_version >= FORMAT_V3,
            self.format_contract_version >= FORMAT_V4,
            self.rollup_lifecycle_enabled,
        )
        .map_err(map_admission_error)
    }

    /// Replaces the default session index with the C10-only hybrid diagnostic.
    ///
    /// This changes only the private synthetic fixture and deliberately makes
    /// its schema fail the normal C05/C06 candidate-shape validation.
    #[cfg(test)]
    pub(crate) fn configure_hybrid_session_index_for_test(
        &mut self,
    ) -> std::result::Result<(), CandidateError> {
        self.verify_write_admission()?;
        configure_hybrid_session_index_for_test(&self.connection)
    }

    #[cfg(test)]
    pub(crate) fn admit_batch_session_locality(
        &mut self,
        batch: &ObservationBatch,
    ) -> Result<AdmissionOutcome> {
        self.verify_write_admission().map_err(map_candidate_error)?;
        v2_admission::admit_compact_batch_session_locality(&mut self.connection, batch)
            .map_err(map_admission_error)
    }

    /// Replaces the full C07 session ordering index with a diagnostic-only
    /// `(session_key, observed_at_unix_ns)` index. This deliberately does not
    /// pass candidate schema validation and is available only to tests.
    #[cfg(test)]
    pub(crate) fn configure_narrow_session_index_for_test(
        &mut self,
    ) -> std::result::Result<(), CandidateError> {
        self.verify_write_admission()?;
        self.connection
            .execute_batch(
                "DROP INDEX agenturm_observations_by_session;
                 CREATE INDEX agenturm_observations_by_session
                     ON agenturm_observations (session_key, observed_at_unix_ns);",
            )
            .map_err(|error| initialization_error("diagnostic narrow session index", error))
    }

    /// Reads the C07 compact observation page.
    pub fn query_observations(&self, query: &ObservationQuery) -> Result<ObservationPage> {
        v2_history::query_observations(&self.connection, query)
    }

    /// Reads the C08 compact current or snapshot-pinned session roster.
    pub fn query_observations_from_sources(
        &self,
        query: &ObservationQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
    ) -> Result<ObservationPage> {
        v2_history::query_observations_from_sources(&self.connection, query, allowed_sources)
    }

    /// Reads host-sample history with the C07 page and source-allowlist rules.
    pub fn query_host_history(
        &self,
        query: &ObservationQuery,
        allowed_sources: Option<&std::collections::BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage> {
        v2_history::query_host_history(&self.connection, query, allowed_sources)
    }

    /// Reads a bounded history page for one exact native turn.
    pub fn query_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
    ) -> Result<ObservationPage> {
        v2_history::query_turn_observations(&self.connection, query, turn_id)
    }

    /// Reads one exact worker anchor inside one turn. `None` selects rows with
    /// no native worker identity.
    pub fn query_worker_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage> {
        v2_history::query_worker_turn_observations(&self.connection, query, turn_id, worker_id)
    }

    /// Reads one exact worker across turns in a native source/session scope.
    pub fn query_worker_observations(
        &self,
        query: &ObservationQuery,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage> {
        v2_history::query_worker_observations(&self.connection, query, worker_id)
    }

    /// Reads the newest bounded page through the grant-scoped tiered reader.
    /// The caller presents the exact content scope, current grant, and
    /// authorized sessions; archived rows are never disclosed without them.
    pub fn observation_page_with_grant(
        &self,
        limit: usize,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.query_observations_with_grant(
            &ObservationQuery::latest(limit),
            scope,
            grant,
            authorized_sessions,
        )
    }

    /// Reads hot and archived rows for one grant's exact source and
    /// authorized sessions through the bounded tiered reader. Bare
    /// `query_observations` remains hot-only and never exposes archived rows.
    pub fn query_observations_with_grant(
        &self,
        query: &ObservationQuery,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_observations_with_grant(
            &self.connection,
            query,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Grant-scoped equivalent of `query_observations_from_sources`.
    pub fn query_observations_from_sources_with_grant(
        &self,
        query: &ObservationQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_observations_from_sources_with_grant(
            &self.connection,
            query,
            allowed_sources,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Grant-scoped equivalent of `query_host_history`.
    pub fn query_host_history_with_grant(
        &self,
        query: &ObservationQuery,
        allowed_sources: Option<&std::collections::BTreeSet<ExtensionId>>,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_host_history_with_grant(
            &self.connection,
            query,
            allowed_sources,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Grant-scoped equivalent of `query_turn_observations`.
    pub fn query_turn_observations_with_grant(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_turn_observations_with_grant(
            &self.connection,
            query,
            turn_id,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Grant-scoped equivalent of `query_worker_turn_observations`.
    pub fn query_worker_turn_observations_with_grant(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_worker_turn_observations_with_grant(
            &self.connection,
            query,
            turn_id,
            worker_id,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Grant-scoped equivalent of `query_worker_observations`.
    pub fn query_worker_observations_with_grant(
        &self,
        query: &ObservationQuery,
        worker_id: Option<&str>,
        scope: &ContentGrantScope,
        grant: &crate::CompactContentGrant,
        authorized_sessions: &std::collections::BTreeSet<String>,
    ) -> Result<ObservationPage> {
        self.require_capability(CompactCapability::ExactEvidenceLocators)?;
        v2_history::query_worker_observations_with_grant(
            &self.connection,
            query,
            worker_id,
            scope,
            grant,
            authorized_sessions,
            self.format_contract_version >= FORMAT_V5,
        )
    }

    /// Reads the C08 compact current or snapshot-pinned session roster.
    pub fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage> {
        v2_roster::query_sessions(&self.connection, query)
    }

    /// Reads the compact roster after applying the source allowlist before
    /// paging.
    pub fn query_sessions_from_sources(
        &self,
        query: &SessionQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
    ) -> Result<SessionPage> {
        v2_roster::query_sessions_from_sources(&self.connection, query, allowed_sources)
    }

    /// Returns `None`: compact session summaries are transactionally current
    /// and do not have a legacy catalog-build state.
    pub fn recent_sessions_during_catalog_build(&self) -> Result<Option<SessionPage>> {
        v2_roster::recent_sessions_during_catalog_build(&self.connection)
    }

    /// Reads the compact current or snapshot-pinned session roster.
    pub fn query_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage> {
        v2_roster::query_roster_sessions(&self.connection, query)
    }

    /// Reads the compact first-screen session roster preview.
    pub fn session_roster_preview(&self, limit: usize) -> Result<SessionPage> {
        v2_roster::session_roster_preview(&self.connection, limit)
    }

    /// Reads the C09 compact usage projection.
    pub fn query_usage_history(
        &self,
        query: &UsageHistoryQuery,
        allowed_sources: Option<&std::collections::BTreeSet<ExtensionId>>,
    ) -> Result<UsageHistoryPage> {
        v2_projections::query_usage_history(&self.connection, query, allowed_sources)
    }

    fn require_rollup_lifecycle_opt_in(&self) -> Result<()> {
        if self.rollup_lifecycle_enabled {
            Ok(())
        } else {
            Err(StoreError::UnsupportedCompactCapability(
                "unadvertised E06 rollup lifecycle",
            ))
        }
    }

    /// Explicit non-advertised test-only opt-in for the E06 lifecycle. It is
    /// intentionally unavailable through capabilities: only a fresh, empty
    /// v3+ store with private storage can enable it, so existing v1-v5
    /// histories never silently report incomplete rollup totals and production
    /// admission/rollup behavior remains unchanged. A fresh-format contract is
    /// still required before this lifecycle can be advertised.
    #[doc(hidden)]
    pub fn enable_unadvertised_rollup_lifecycle_for_test(&mut self) -> Result<()> {
        if !self.created_fresh || self.format_contract_version < FORMAT_V3 {
            return Err(StoreError::Invalid(
                "rollup lifecycle opt-in requires a fresh v3 or newer store",
            ));
        }
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        let has_history: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM agenturm_history_batches)
                 OR EXISTS(SELECT 1 FROM agenturm_observations)",
            [],
            |row| row.get(0),
        )?;
        if has_history {
            return Err(StoreError::Invalid(
                "rollup lifecycle opt-in requires a fresh store with no admitted history",
            ));
        }
        self.connection.execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [ROLLUP_LIFECYCLE_OPT_IN_KEY],
        )?;
        self.rollup_lifecycle_enabled = true;
        Ok(())
    }

    /// Stores the explicit local-day calendar used to assign future usage and
    /// host observations to bounded buckets. The caller supplies zone identity
    /// and transitions; the store never guesses process timezone rules, and
    /// admission fails until a calendar is configured. Reconfiguration changes
    /// only subsequent admissions: existing buckets keep their original zone,
    /// label and bounds and are never retroactively reassigned.
    pub fn configure_rollup_calendar(&mut self, calendar: &RollupCalendar) -> Result<()> {
        self.require_rollup_lifecycle_opt_in()?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_admission::configure_compact_rollup_calendar(&mut self.connection, calendar)
            .map_err(map_admission_error)
    }

    /// Reads authorized usage rollup buckets at an optional pinned snapshot.
    /// Source authorization is enforced before resolving the snapshot; unknown
    /// counters and incomplete coverage remain explicit in each bucket.
    pub fn query_usage_rollups(
        &self,
        query: &UsageRollupQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
        snapshot: Option<ReadSnapshot>,
    ) -> Result<UsageRollupPage> {
        self.require_rollup_lifecycle_opt_in()?;
        let source = ExtensionId::parse(query.scope.source_id.clone())
            .map_err(|_| StoreError::Invalid("usage rollup source is invalid"))?;
        if !allowed_sources.contains(&source) {
            return Err(StoreError::Invalid(
                "usage rollup source is outside the authorized query",
            ));
        }
        self.verify_private_telemetry_storage()?;
        let transaction = self.connection.unchecked_transaction()?;
        let (canonical_snapshot, _) = v2_projections::resolve_snapshot(&transaction, snapshot)?;
        let page = usage_rollup::query_usage_rollups_in(&transaction, query, canonical_snapshot)
            .map_err(StoreError::CompactStore)?;
        drop(transaction);
        Ok(page)
    }

    /// Reads authorized hourly host rollup buckets at an optional pinned
    /// snapshot. Only host sources and valid supported metrics are aggregated.
    pub fn query_host_rollups(
        &self,
        query: &HostRollupQuery,
        allowed_sources: &std::collections::BTreeSet<ExtensionId>,
        snapshot: Option<ReadSnapshot>,
    ) -> Result<HostRollupPage> {
        self.require_rollup_lifecycle_opt_in()?;
        let source = ExtensionId::parse(query.source_id.clone())
            .map_err(|_| StoreError::Invalid("host rollup source is invalid"))?;
        if !allowed_sources.contains(&source) {
            return Err(StoreError::Invalid(
                "host rollup source is outside the authorized query",
            ));
        }
        self.verify_private_telemetry_storage()?;
        let transaction = self.connection.unchecked_transaction()?;
        let (canonical_snapshot, _) = v2_projections::resolve_snapshot(&transaction, snapshot)?;
        let page = host_rollup::query_host_rollups_in(&transaction, query, canonical_snapshot)
            .map_err(StoreError::CompactStore)?;
        drop(transaction);
        Ok(page)
    }

    /// Folds affected rollup details into bounded retained totals before
    /// removing compact observations older than `cutoff_unix_ns`, then advances
    /// the compact retention barrier and drops superseded rollup versions.
    pub fn prune_observations_before(
        &mut self,
        cutoff_unix_ns: u64,
    ) -> Result<crate::RetentionOutcome> {
        self.require_rollup_lifecycle_opt_in()?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_admission::prune_compact_observations_before(&mut self.connection, cutoff_unix_ns)
            .map_err(map_admission_error)
    }

    /// Executes one bounded resumable compact-retention batch. This non-advertised
    /// test hook lets interruption/recovery tests observe committed cursors.
    #[doc(hidden)]
    pub fn prune_observations_before_batch_for_test(
        &mut self,
        cutoff_unix_ns: u64,
        limit: usize,
    ) -> Result<(crate::RetentionOutcome, bool)> {
        self.require_rollup_lifecycle_opt_in()?;
        self.verify_write_admission().map_err(map_candidate_error)?;
        self.verify_private_telemetry_storage()?;
        v2_admission::prune_compact_observations_batch_before(
            &mut self.connection,
            cutoff_unix_ns,
            limit,
        )
        .map_err(map_admission_error)
    }

    /// Returns the history identity bound into compact snapshots.
    pub fn history_identity(&self) -> Result<String> {
        crate::read_history_identity(&self.connection)
    }

    /// Reads a source's opaque cursor through the compact admission schema.
    pub fn source_cursor(&self, source_id: &str) -> Result<Option<String>> {
        v2_admission::compact_source_cursor(&self.connection, source_id)
            .map_err(|error| StoreError::CompactStore(error.to_string()))
    }

    fn verify_write_admission(&self) -> std::result::Result<(), CandidateError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(lease) = &self.writer_lease {
            lease
                .verify_admission()
                .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
        }
        Ok(())
    }

    fn verify_private_telemetry_storage(&self) -> Result<()> {
        const REQUIRED: &str = "telemetry payloads require a private leased compact history";
        self.verify_write_admission().map_err(map_candidate_error)?;

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::MetadataExt;

            let lease = self
                .writer_lease
                .as_ref()
                .ok_or(StoreError::Invalid(REQUIRED))?;
            lease.verify_admission().map_err(StoreError::WriterLease)?;
            let database =
                fs::symlink_metadata(lease.database_path()).map_err(StoreError::WriterLease)?;
            let lock = fs::symlink_metadata(lease.lock_path()).map_err(StoreError::WriterLease)?;
            if !database.is_file()
                || !lock.is_file()
                || database.mode() & 0o7777 != 0o600
                || lock.mode() & 0o7777 != 0o600
                || database.nlink() != 1
                || lock.nlink() != 1
                || database.uid() != lock.uid()
            {
                return Err(StoreError::Invalid(REQUIRED));
            }
            for suffix in ["-wal", "-shm"] {
                let mut sidecar_path = lease.database_path().as_os_str().to_os_string();
                sidecar_path.push(suffix);
                let sidecar_path = PathBuf::from(sidecar_path);
                match fs::symlink_metadata(&sidecar_path) {
                    Ok(sidecar)
                        if sidecar.is_file()
                            && sidecar.mode() & 0o7777 == 0o600
                            && sidecar.nlink() == 1
                            && sidecar.uid() == database.uid() => {}
                    Ok(_) => return Err(StoreError::Invalid(REQUIRED)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(StoreError::WriterLease(error)),
                }
            }
            lease.verify_admission().map_err(StoreError::WriterLease)?;
            Ok(())
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Err(StoreError::Invalid(REQUIRED))
        }
    }

    /// Returns the same SQLite connection used by the typed admission and
    /// reader methods. Only C10's raw inventory/profiling diagnostics use it.
    #[cfg(test)]
    pub(crate) fn diagnostic_connection(&self) -> &Connection {
        &self.connection
    }

    fn validate_shape(&self) -> std::result::Result<(), CandidateError> {
        validate_candidate_shape(&self.connection).map(|_| ())
    }

    #[cfg(test)]
    fn create_failing_after(
        stage: InitializationStage,
    ) -> std::result::Result<Self, CandidateError> {
        Self::create_inner(Some(stage))
    }
}

fn absolute_database_path(path: &Path) -> std::result::Result<std::path::PathBuf, CandidateError> {
    let absolute = std::path::absolute(path)
        .map_err(|error| initialization_error("resolve compact database path", error))?;
    let basename = absolute.file_name().ok_or(CandidateError::SchemaMismatch(
        "compact database path has no filename",
    ))?;
    let parent = absolute.parent().ok_or(CandidateError::SchemaMismatch(
        "compact database path has no parent",
    ))?;
    let parent = fs::canonicalize(parent)
        .map_err(|error| initialization_error("resolve compact database directory", error))?;
    Ok(parent.join(basename))
}

fn reserve_new_candidate_file(path: &Path) -> std::result::Result<File, CandidateError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| initialization_error("reserve new compact database", error))
    }
    #[cfg(not(unix))]
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| initialization_error("reserve new compact database", error))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reserved_file_matches_path(path: &Path, reservation: &File) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let reserved = reservation.metadata()?;
    let named = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(reserved.is_file()
        && named.is_file()
        && reserved.nlink() == 1
        && named.nlink() == 1
        && reserved.dev() == named.dev()
        && reserved.ino() == named.ino())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_reserved_identity(
    path: &Path,
    reservation: &File,
    lease: &WriterLease,
) -> std::result::Result<(), CandidateError> {
    use std::os::unix::fs::MetadataExt;
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    let reserved = reservation
        .metadata()
        .map_err(|error| initialization_error("inspect reserved compact database", error))?;
    let lease_target = fs::symlink_metadata(lease.database_path())
        .map_err(|error| initialization_error("inspect leased compact database", error))?;
    let lexical_target = fs::canonicalize(path)
        .map_err(|error| initialization_error("resolve leased compact database", error))?;
    if !reserved_file_matches_path(path, reservation)
        .map_err(|error| initialization_error("verify reserved compact database", error))?
        || !lease_target.is_file()
        || lease_target.nlink() != 1
        || reserved.dev() != lease_target.dev()
        || reserved.ino() != lease_target.ino()
        || lexical_target != lease.database_path()
    {
        return Err(CandidateError::WriterLease(
            "reserved compact database identity changed before SQLite open".to_owned(),
        ));
    }
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_reserved_database_file(path: &Path, reservation: &File) {
    if reserved_file_matches_path(path, reservation).unwrap_or(false) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cleanup_after_lease_acquisition_failure(
    path: &Path,
    reservation: &File,
    error: &std::io::Error,
) {
    if error.kind() != std::io::ErrorKind::WouldBlock {
        remove_reserved_database_file(path, reservation);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_owned_database_files(path: &Path, reservation: &File, lease: &WriterLease) {
    if lease.verify_admission().is_err()
        || !reserved_file_matches_path(path, reservation).unwrap_or(false)
    {
        return;
    }
    // The failed SQLite connection has already been dropped by the caller.
    // SQLite removes its own transient sidecars on final close; avoid unlinking
    // any pathname that was not itself identity-bound to our reservation.
    if lease.verify_admission().is_ok()
        && reserved_file_matches_path(path, reservation).unwrap_or(false)
    {
        let _ = fs::remove_file(path);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cleanup_failed_creation(path: &Path, reservation: &File, lease: &WriterLease) {
    if lease.verify_admission().is_ok() {
        remove_owned_database_files(path, reservation, lease);
    } else {
        // A broken lease identity must not strand our unchanged empty reserve.
        // The reservation FD still lets us remove only that inode; if the path
        // was replaced, this check leaves the replacement untouched.
        remove_reserved_database_file(path, reservation);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_fresh_reservation(
    path: &Path,
    reservation: &File,
    lease: &WriterLease,
) -> std::result::Result<(), CandidateError> {
    match verify_reserved_identity(path, reservation, lease) {
        Ok(()) => Ok(()),
        Err(error) => {
            cleanup_failed_creation(path, reservation, lease);
            Err(error)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_new_candidate_connection(
    path: &Path,
    reservation: &File,
    lease: &WriterLease,
) -> std::result::Result<Connection, CandidateError> {
    verify_reserved_identity(path, reservation, lease)?;
    let connection = Connection::open_with_flags(
        lease.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("open new compact database", error))?;
    verify_reserved_identity(path, reservation, lease)?;
    Ok(connection)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_leased_candidate_connection(
    lease: &WriterLease,
) -> std::result::Result<Connection, CandidateError> {
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    let connection = Connection::open_with_flags(
        lease.database_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("open existing compact candidate", error))?;
    lease
        .verify_admission()
        .map_err(|error| CandidateError::WriterLease(error.to_string()))?;
    Ok(connection)
}

/// Validates that an existing file is a compact schema-36 database of the
/// expected shape and returns its format contract version, without taking a
/// writer lease or opening it for writing.
///
/// Use this for inputs that are only read, such as a backup source or a
/// restore archive. It performs the same exact-shape validation as
/// [`Self::open_existing`] and never initializes or migrates the file. It
/// does not run whole-store integrity; callers that copy or publish data
/// must run [`Self::check_integrity`] on the copy.
pub(crate) fn preflight_existing(path: &Path) -> Result<i64> {
    preflight_existing_format(path).map_err(map_candidate_error)
}

fn preflight_existing_format(path: &Path) -> std::result::Result<i64, CandidateError> {
    let path = absolute_database_path(path)?;
    let connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("preflight compact candidate", error))?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| initialization_error("preflight compact candidate", error))?;
    let format_contract_version = validate_candidate_shape(&transaction)?;
    transaction
        .commit()
        .map_err(|error| initialization_error("finish compact candidate preflight", error))?;
    Ok(format_contract_version)
}

fn preflight_existing_candidate(path: &Path) -> std::result::Result<(), CandidateError> {
    let connection = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("preflight compact candidate", error))?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| initialization_error("preflight compact candidate", error))?;
    validate_candidate_shape(&transaction)?;
    transaction
        .commit()
        .map_err(|error| initialization_error("finish compact candidate preflight", error))
}

/// The C10 experiment's hybrid schema deliberately fails the production
/// candidate validator. This narrow test-only preflight accepts only its
/// format markers and three expected C10 schema objects; it is not a reusable
/// or production reopen path.
#[cfg(test)]
fn preflight_hybrid_c10_candidate_for_test(path: &Path) -> std::result::Result<(), CandidateError> {
    let connection = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| initialization_error("preflight C10 hybrid test candidate", error))?;
    validate_hybrid_c10_shape_for_test(&connection).map(|_| ())
}

/// Reopens only a locally generated C10 hybrid fixture for typed parity reads.
/// The test seam checks schema identity and the expected C10 objects, but
/// intentionally does not claim production exact-shape validation.
#[cfg(test)]
fn validate_hybrid_c10_shape_for_test(
    connection: &Connection,
) -> std::result::Result<i64, CandidateError> {
    let user_version = connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite user_version is unreadable"))?;
    let application_id = connection
        .pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite application_id is unreadable"))?;
    let format_marker = metadata_value(connection, FORMAT_KEY)?;
    let format_contract_version = metadata_value(connection, VERSION_KEY)?
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or(CandidateError::SchemaMismatch(
            "compact schema-36 format contract marker is invalid",
        ))?;
    let target_schema_version =
        metadata_value(connection, TARGET_VERSION_KEY)?.and_then(|value| value.parse::<i64>().ok());
    if user_version != COMPACT_SCHEMA36_CONTRACT.target_schema_version
        || application_id != 0
        || format_marker.as_deref() != Some(COMPACT_SCHEMA36_CONTRACT.format_marker)
        || ![
            COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
            FORMAT_V3,
            FORMAT_V4,
            FORMAT_V5,
        ]
        .contains(&format_contract_version)
        || target_schema_version != Some(COMPACT_SCHEMA36_CONTRACT.target_schema_version)
    {
        return Err(CandidateError::SchemaMismatch(
            "C10 hybrid compact format markers are invalid",
        ));
    }

    let objects = schema_object_inventory(connection)?;
    let actual_hybrid_objects = objects
        .keys()
        .filter(|(_, name)| {
            name.starts_with("agenturm_c10_") || name == "agenturm_observations_by_dense_session"
        })
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let expected_hybrid_objects = [
        (
            "index".to_owned(),
            "agenturm_observations_by_dense_session".to_owned(),
        ),
        (
            "table".to_owned(),
            "agenturm_c10_dense_session_groups".to_owned(),
        ),
        (
            "trigger".to_owned(),
            "agenturm_c10_test_promote_dense_session_groups".to_owned(),
        ),
    ]
    .into_iter()
    .collect::<std::collections::BTreeSet<_>>();
    if actual_hybrid_objects != expected_hybrid_objects {
        return Err(CandidateError::SchemaMismatch(
            "C10 hybrid schema objects are missing, unexpected, or drifted",
        ));
    }
    let promoted_column: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('agenturm_observations')
             WHERE name = 'c10_test_order_promoted'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| {
            CandidateError::SchemaMismatch("C10 hybrid observation column is unreadable")
        })?;
    if promoted_column != 1 {
        return Err(CandidateError::SchemaMismatch(
            "C10 hybrid observation column is missing",
        ));
    }
    Ok(format_contract_version)
}

fn configure_reopened_candidate_connection(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|error| initialization_error("read compact journal mode", error))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(CandidateError::SchemaMismatch(
            "disk compact candidate must retain WAL journal mode",
        ));
    }
    for (name, value, stage) in [
        ("synchronous", "FULL", "configure full synchronization"),
        ("foreign_keys", "ON", "configure foreign keys"),
        ("secure_delete", "ON", "configure secure deletion"),
        ("wal_autocheckpoint", "0", "preserve WAL frames"),
    ] {
        connection
            .pragma_update(None, name, value)
            .map_err(|error| initialization_error(stage, error))?;
    }
    Ok(())
}

/// Validates one schema-36 compact file for ordinary `Store` open dispatch.
pub(crate) fn validate_compact_schema(connection: &Connection) -> Result<()> {
    validate_candidate_shape(connection)
        .map(|_| ())
        .map_err(map_candidate_error)
}

/// Applies the compact reopen pragmas after ordinary `Store` open validation.
pub(crate) fn configure_dispatched_compact_connection(connection: &Connection) -> Result<()> {
    configure_reopened_candidate_connection(connection).map_err(map_candidate_error)
}

fn initialization_error(stage: &'static str, error: impl Display) -> CandidateError {
    CandidateError::Initialization {
        stage,
        detail: error.to_string(),
    }
}

fn map_candidate_error(error: CandidateError) -> StoreError {
    StoreError::CompactStore(error.to_string())
}

fn map_admission_error(error: AdmissionError) -> StoreError {
    match error {
        AdmissionError::Invalid(message) => StoreError::Invalid(message),
        AdmissionError::RequestConflict => StoreError::RequestConflict,
        AdmissionError::StaleCursor => StoreError::StaleCursor,
        AdmissionError::EventConflict { event_id } => StoreError::EventConflict { event_id },
        AdmissionError::CorruptState(message) => StoreError::Invalid(message),
        AdmissionError::InjectedFailure => StoreError::InjectedFailure,
        AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        AdmissionError::SnapshotReplaced => StoreError::SnapshotReplaced,
        AdmissionError::Sqlite(error) => StoreError::Sqlite(error),
        AdmissionError::Serialization(error) => StoreError::Serialization(error),
        other => StoreError::CompactStore(other.to_string()),
    }
}

fn validate_evidence_owner_for_grant(
    scope: &ContentGrantScope,
    grant: &crate::CompactContentGrant,
    owner: &EvidenceOwner,
) -> Result<()> {
    if grant.scope() != scope || owner.source_id() != scope.source_id().as_str() {
        return Err(StoreError::Invalid(
            "evidence owner does not match the authorized source",
        ));
    }

    let mut expected_domain = String::with_capacity(64);
    for byte in grant.binding_fingerprint() {
        use std::fmt::Write as _;
        write!(&mut expected_domain, "{byte:02x}").expect("writing to a String cannot fail");
    }
    if owner.access_domain() != expected_domain {
        return Err(StoreError::Invalid(
            "evidence owner does not match the current grant binding",
        ));
    }
    Ok(())
}

fn validate_evidence_owner_in_history(
    transaction: &rusqlite::Transaction<'_>,
    owner: &EvidenceOwner,
    watermark: u64,
) -> Result<()> {
    let source_key: Option<i64> = transaction
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            [owner.source_id().as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(source_key) = source_key else {
        return Err(StoreError::Invalid(
            "evidence owner source is not present in admitted history",
        ));
    };
    let watermark = i64::try_from(watermark)
        .map_err(|_| StoreError::Invalid("evidence snapshot watermark is out of range"))?;
    let has_admitted_scope: bool = match owner.session_id() {
        Some(session_id) => {
            let session_key: Option<i64> = transaction
                .query_row(
                    "SELECT session_key FROM agenturm_v2_session_keys
                      WHERE source_key = ?1 AND session_id = ?2",
                    params![source_key, session_id.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(session_key) = session_key {
                transaction.query_row(
                    "SELECT EXISTS (
                         SELECT 1 FROM agenturm_observations
                          WHERE source_key = ?1 AND session_key = ?2
                            AND scope = 'session' AND history_sequence <= ?3
                     )",
                    params![source_key, session_key, watermark],
                    |row| row.get(0),
                )?
            } else {
                false
            }
        }
        None => transaction.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM agenturm_observations
                  WHERE source_key = ?1 AND session_key IS NULL
                    AND scope = 'source' AND history_sequence <= ?2
             )",
            params![source_key, watermark],
            |row| row.get(0),
        )?,
    };
    if !has_admitted_scope {
        return Err(StoreError::Invalid(
            "evidence owner session is outside admitted history at this snapshot",
        ));
    }
    Ok(())
}

fn map_evidence_error(error: EvidenceBlockError) -> StoreError {
    StoreError::CompactStore(error.to_string())
}

fn map_work_summary_error(error: work_summary::WorkSummaryError) -> StoreError {
    StoreError::CompactStore(error.to_string())
}

/// Installs a test-only hybrid session index and transactionally classifies
/// already-admitted dense `(session, timestamp)` groups.
///
/// The narrow index remains available to other compact readers. Only C07's
/// test-only hybrid reader consults the sparse group directory and dense
/// ordered index. Production schema, validation, and admission do not use
/// these objects.
#[cfg(test)]
pub(crate) fn configure_hybrid_session_index_for_test(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    const PROMOTION_THRESHOLD: usize = 32;
    let threshold = i64::try_from(PROMOTION_THRESHOLD)
        .map_err(|error| initialization_error("hybrid promotion threshold", error))?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| initialization_error("hybrid index transaction", error))?;
    transaction
        .execute_batch(&format!(
            "ALTER TABLE agenturm_observations
                 ADD COLUMN c10_test_order_promoted INTEGER NOT NULL DEFAULT 0
                 CHECK (c10_test_order_promoted IN (0, 1));

             CREATE TABLE agenturm_c10_dense_session_groups (
                 session_key INTEGER NOT NULL,
                 observed_at_unix_ns INTEGER NOT NULL,
                 row_count INTEGER NOT NULL CHECK (row_count >= {threshold}),
                 min_history_sequence INTEGER NOT NULL CHECK (min_history_sequence > 0),
                 PRIMARY KEY (session_key, observed_at_unix_ns)
             ) WITHOUT ROWID;

             INSERT INTO agenturm_c10_dense_session_groups
                 (session_key, observed_at_unix_ns, row_count, min_history_sequence)
             SELECT session_key, observed_at_unix_ns, COUNT(*), MIN(history_sequence)
             FROM agenturm_observations
             WHERE session_key IS NOT NULL
             GROUP BY session_key, observed_at_unix_ns
             HAVING COUNT(*) >= {threshold};

             UPDATE agenturm_observations
             SET c10_test_order_promoted = 1
             WHERE session_key IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM agenturm_c10_dense_session_groups AS dense
                   WHERE dense.session_key = agenturm_observations.session_key
                     AND dense.observed_at_unix_ns =
                         agenturm_observations.observed_at_unix_ns
               );

             DROP INDEX agenturm_observations_by_session;
             CREATE INDEX agenturm_observations_by_session
                 ON agenturm_observations (session_key, observed_at_unix_ns);
             CREATE INDEX agenturm_observations_by_dense_session
                 ON agenturm_observations
                    (session_key, observed_at_unix_ns, event_id, revision)
                 WHERE c10_test_order_promoted = 1;

             CREATE TRIGGER agenturm_c10_test_promote_dense_session_groups
             AFTER INSERT ON agenturm_observations
             WHEN NEW.session_key IS NOT NULL
             BEGIN
                 UPDATE agenturm_c10_dense_session_groups
                 SET row_count = row_count + 1
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns;

                 INSERT OR IGNORE INTO agenturm_c10_dense_session_groups
                     (session_key, observed_at_unix_ns, row_count,
                      min_history_sequence)
                 SELECT NEW.session_key, NEW.observed_at_unix_ns, COUNT(*),
                        MIN(history_sequence)
                 FROM agenturm_observations
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns
                   AND NOT EXISTS (
                       SELECT 1
                       FROM agenturm_c10_dense_session_groups AS dense
                       WHERE dense.session_key = NEW.session_key
                         AND dense.observed_at_unix_ns = NEW.observed_at_unix_ns
                   )
                 HAVING COUNT(*) >= {threshold};

                 UPDATE agenturm_observations
                 SET c10_test_order_promoted = 1
                 WHERE session_key = NEW.session_key
                   AND observed_at_unix_ns = NEW.observed_at_unix_ns
                   AND c10_test_order_promoted = 0
                   AND EXISTS (
                       SELECT 1 FROM agenturm_c10_dense_session_groups AS dense
                       WHERE dense.session_key = NEW.session_key
                         AND dense.observed_at_unix_ns = NEW.observed_at_unix_ns
                   );
             END;"
        ))
        .map_err(|error| initialization_error("hybrid session index", error))?;
    transaction
        .commit()
        .map_err(|error| initialization_error("hybrid index commit", error))
}

/// Matches the writable V1 Store's WAL durability settings and disables
/// automatic checkpoints on both connections so the actual WAL remains
/// available for the sealed profiler snapshot.
pub(crate) fn configure_retention_neutral_journal(
    connection: &Connection,
) -> std::result::Result<(), CandidateError> {
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|error| initialization_error("configure WAL journal", error))?;
    let journal_mode: String = connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|error| initialization_error("read WAL journal mode", error))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(CandidateError::Initialization {
            stage: "configure WAL journal",
            detail: format!("SQLite selected journal mode {journal_mode:?}, expected WAL"),
        });
    }
    for (name, value, stage) in [
        ("synchronous", "FULL", "configure full synchronization"),
        ("foreign_keys", "ON", "configure foreign keys"),
        ("secure_delete", "ON", "configure secure deletion"),
        ("wal_autocheckpoint", "0", "preserve WAL frames"),
    ] {
        connection
            .pragma_update(None, name, value)
            .map_err(|error| initialization_error(stage, error))?;
    }
    Ok(())
}

fn reject_existing_database_sidecars(path: &Path) -> std::result::Result<(), CandidateError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        let sidecar: std::path::PathBuf = sidecar.into();
        match fs::symlink_metadata(&sidecar) {
            Ok(_) => {
                return Err(CandidateError::Initialization {
                    stage: "reserve new compact database",
                    detail: format!("refusing existing SQLite sidecar {}", sidecar.display()),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(initialization_error(
                    "inspect compact database sidecar",
                    error,
                ));
            }
        }
    }
    Ok(())
}

fn fail_after_if_requested(
    requested: Option<InitializationStage>,
    completed: InitializationStage,
) -> std::result::Result<(), CandidateError> {
    if requested == Some(completed) {
        return Err(CandidateError::InjectedInitializationFailure(stage_name(
            completed,
        )));
    }
    Ok(())
}

const fn stage_name(stage: InitializationStage) -> &'static str {
    match stage {
        InitializationStage::C05Schema => "C05 schema",
        InitializationStage::C06Indexes => "C06 indexes",
        InitializationStage::C09AuxiliarySchema => "C09 auxiliary schema",
        InitializationStage::CandidateIdentity => "candidate identity",
    }
}

fn metadata_value(
    connection: &Connection,
    key: &str,
) -> std::result::Result<Option<String>, CandidateError> {
    connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| CandidateError::SchemaMismatch("candidate metadata is unreadable"))
}

fn schema_sql(
    connection: &Connection,
    name: &str,
) -> std::result::Result<Option<String>, CandidateError> {
    connection
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| CandidateError::SchemaMismatch("auxiliary schema is unreadable"))
}

type SchemaObjectInventory = std::collections::BTreeMap<(String, String), String>;

fn schema_object_inventory(
    connection: &Connection,
) -> std::result::Result<SchemaObjectInventory, CandidateError> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, sql FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%'
             ORDER BY type, name",
        )
        .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        })
        .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
    rows.map(|row| {
        let (kind, name, sql) = row
            .map_err(|_| CandidateError::SchemaMismatch("schema object inventory is unreadable"))?;
        Ok(((kind, name), sql))
    })
    .collect()
}

fn expected_schema_object_inventory() -> std::result::Result<SchemaObjectInventory, CandidateError>
{
    expected_schema_object_inventory_for_format(COMPACT_SCHEMA36_CONTRACT.format_contract_version)
}

fn format_v3_schema_fragments() -> [&'static str; 5] {
    [
        evidence_blocks::SCHEMA_FRAGMENT,
        replay_index::SCHEMA_FRAGMENT,
        work_summary::SCHEMA_FRAGMENT,
        usage_rollup::USAGE_ROLLUP_SCHEMA_FRAGMENT,
        host_rollup::HOST_ROLLUP_SCHEMA_FRAGMENT,
    ]
}

fn expected_schema_object_inventory_for_format(
    format_contract_version: i64,
) -> std::result::Result<SchemaObjectInventory, CandidateError> {
    let expected = Connection::open_in_memory()
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    expected
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_admission::create_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_indexes::install_indexes(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    v2_projections::install_projection_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    if format_contract_version == COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version {
        expected
            .execute_batch("DROP TABLE agenturm_telemetry_payloads;")
            .map_err(|_| CandidateError::SchemaMismatch("cannot build compact schema reference"))?;
    } else if format_contract_version >= FORMAT_V3 {
        for fragment in format_v3_schema_fragments() {
            expected.execute_batch(fragment).map_err(|_| {
                CandidateError::SchemaMismatch("cannot build compact schema reference")
            })?;
        }
        if format_contract_version >= FORMAT_V4 {
            expected
                .execute_batch(evidence_locator::SCHEMA_FRAGMENT)
                .map_err(|_| {
                    CandidateError::SchemaMismatch("cannot build compact schema reference")
                })?;
        }
        if format_contract_version >= FORMAT_V5 {
            content_grant::create_fresh_v5_schema(&expected).map_err(|_| {
                CandidateError::SchemaMismatch("cannot build compact schema reference")
            })?;
            crate::v5_locator_index::install_fresh_schema(&expected).map_err(|_| {
                CandidateError::SchemaMismatch("cannot build compact schema reference")
            })?;
        }
    }
    schema_object_inventory(&expected)
}

fn validate_auxiliary_schema(
    connection: &Connection,
    format_contract_version: i64,
) -> std::result::Result<(), CandidateError> {
    // Ask the authoritative C09 installer to construct a reference schema in
    // an isolated in-memory database, then compare the exact SQLite contracts.
    let expected = Connection::open_in_memory()
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    expected
        .execute_batch(
            "CREATE TABLE agenturm_store_meta (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            )",
        )
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    v2_projections::install_projection_schema(&expected)
        .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    if format_contract_version >= FORMAT_V5 {
        content_grant::create_fresh_v5_schema(&expected)
            .map_err(|_| CandidateError::SchemaMismatch("cannot build C09 schema reference"))?;
    }

    for table in AUXILIARY_TABLES {
        if schema_sql(connection, table)? != schema_sql(&expected, table)? {
            return Err(CandidateError::SchemaMismatch(
                "C09 auxiliary table definition is missing or drifted",
            ));
        }
    }
    Ok(())
}

/// Validates the explicit schema-36 compact marker and one exact object
/// inventory. Format v1 retains the C24 shape; v2 adds telemetry admission;
/// v3 adds the D/E schema fragments; v4 adds only the D03 locator ledger; v5
/// composes the approved metadata-grant CHECK with the ordered active-locator
/// index. No version migrates or relabels a schema-35 source or C01's
/// schema-36 wide clone.
fn validate_candidate_shape(connection: &Connection) -> std::result::Result<i64, CandidateError> {
    let user_version = connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite user_version is unreadable"))?;
    if user_version != COMPACT_SCHEMA36_CONTRACT.target_schema_version {
        return Err(CandidateError::SchemaMismatch(
            "compact stores must use SQLite user_version 36",
        ));
    }

    let application_id = connection
        .pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
        .map_err(|_| CandidateError::SchemaMismatch("SQLite application_id is unreadable"))?;
    if application_id != 0 {
        return Err(CandidateError::SchemaMismatch(
            "compact stores must not claim a legacy application ID",
        ));
    }

    let format_marker = metadata_value(connection, FORMAT_KEY)?;
    let format_contract_version = metadata_value(connection, VERSION_KEY)?
        .and_then(|value| value.parse::<i64>().ok())
        .ok_or(CandidateError::SchemaMismatch(
            "compact schema-36 format contract marker is invalid",
        ))?;
    let target_schema_version =
        metadata_value(connection, TARGET_VERSION_KEY)?.and_then(|value| value.parse::<i64>().ok());
    if format_marker.as_deref() != Some(COMPACT_SCHEMA36_CONTRACT.format_marker)
        || ![
            COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version,
            COMPACT_SCHEMA36_CONTRACT.format_contract_version,
            FORMAT_V3,
            FORMAT_V4,
            FORMAT_V5,
        ]
        .contains(&format_contract_version)
        || target_schema_version != Some(COMPACT_SCHEMA36_CONTRACT.target_schema_version)
    {
        return Err(CandidateError::SchemaMismatch(
            "compact schema-36 format contract marker is invalid",
        ));
    }
    let has_telemetry_payload_table =
        format_contract_version >= COMPACT_SCHEMA36_CONTRACT.format_contract_version;

    v2_admission::validate_schema_for_format(connection, has_telemetry_payload_table)
        .map_err(|_| CandidateError::SchemaMismatch("C05 compact schema is invalid"))?;
    v2_indexes::validate_indexes(connection)
        .map_err(|_| CandidateError::SchemaMismatch("C06 compact indexes are invalid"))?;
    validate_auxiliary_schema(connection, format_contract_version)?;
    if format_contract_version >= FORMAT_V3 {
        replay_index::validate_schema(connection)
            .map_err(|_| CandidateError::SchemaMismatch("D06 replay schema is invalid"))?;
    }
    if format_contract_version >= FORMAT_V4 {
        if format_contract_version >= FORMAT_V5 {
            evidence_locator::validate_schema_v5(connection)
                .map_err(|_| CandidateError::SchemaMismatch("D03 V5 locator schema is invalid"))?;
        } else {
            evidence_locator::validate_schema(connection)
                .map_err(|_| CandidateError::SchemaMismatch("D03 locator schema is invalid"))?;
        }
    }
    if format_contract_version >= FORMAT_V5 {
        crate::v5_locator_index::validate_schema(connection)
            .map_err(|_| CandidateError::SchemaMismatch("V5 ordered locator index is invalid"))?;
    }
    if schema_object_inventory(connection)?
        != expected_schema_object_inventory_for_format(format_contract_version)?
    {
        return Err(CandidateError::SchemaMismatch(
            "compact schema object inventory is missing, unexpected, or drifted",
        ));
    }
    crate::read_history_identity(connection)
        .map_err(|_| CandidateError::SchemaMismatch("history identity is unavailable"))?;
    Ok(format_contract_version)
}

#[cfg(test)]
#[path = "history_compactor.rs"]
#[allow(clippy::duplicate_mod)]
mod history_compactor;

#[cfg(test)]
#[path = "v2_c10_tests.rs"]
mod c10_tests;

#[cfg(test)]
#[path = "v2_c10_disk.rs"]
mod c10_disk;

#[cfg(test)]
#[path = "v2_d08g_tests.rs"]
mod d08g_tests;

#[cfg(test)]
#[path = "v2_d08_grant_authority.rs"]
mod v2_d08_grant_authority;
