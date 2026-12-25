//! Read-only cleanup preview for Agenturm V2.
//!
//! The preview snapshots the caller database into a private temporary
//! directory, opens that copy read-only, pins one history snapshot and
//! evaluation time, and classifies bounded observation pages. It never writes
//! caller files, changes policy or retention state, acquires a writer lease,
//! runs discovery, or reports exact physical savings from logical row counts.
//!
//! Saved-task, pending-request, and pinned-evidence protection are checked from
//! read-only snapshots of the protected workspace ledger, its E07 protection
//! sidecar, and the pending request projection. When any protection dimension
//! cannot be verified, scanned candidate records are marked unknown and
//! ineligible instead of being assumed unprotected.

#[cfg(test)]
#[path = "cleanup_preview_missing_sidecar_tests.rs"]
mod missing_sidecar_tests;

use crate::evidence_protection::PinnedEvidence;
use crate::request_index_page::RequestQuery;
use crate::retention_plan::{
    ProtectionKind, RetentionAge, RetentionCandidate, RetentionDisposition, RetentionPlanContext,
    RetentionProtection, classify_bounded, read_retention_fact_snapshot,
};
use crate::storage_profile::{
    LimitOrigin, STORAGE_PROFILE_METADATA_KEY, StorageCategory, StorageProfile, StorageProfileKind,
    StoreLifecycle,
};
use crate::storage_status::ProfileState;
use crate::{
    ObservationIdentity, ObservationKind, Store, StoreError, StoredObservation, StoredScope,
};
use agenturm_kernel::ReadSnapshot;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Versioned JSON contract for `agenturm storage cleanup --dry-run`.
pub const CLEANUP_PREVIEW_SCHEMA: &str = "agenturm-storage-v2-cleanup-preview/1";
/// Maximum observations read per keyset page.
pub const CLEANUP_PREVIEW_PAGE_SIZE: usize = 64;
/// Maximum observation pages read by one preview.
pub const CLEANUP_PREVIEW_MAX_PAGES: usize = 8;
/// Maximum observations read by one preview.
pub const CLEANUP_PREVIEW_MAX_RECORDS: usize =
    CLEANUP_PREVIEW_PAGE_SIZE * CLEANUP_PREVIEW_MAX_PAGES;

const SNAPSHOT_ATTEMPTS: usize = 3;
const SNAPSHOT_CHUNK_BYTES: usize = 1024 * 1024;
const PROTECTION_PAGE_SIZE: usize = 64;
const PROTECTION_MAX_PAGES: usize = 8;
const PENDING_PAGE_LIMIT: usize = 128;
const PENDING_MAX_PAGES: usize = 8;
const WORKSPACE_APPLICATION_ID: i64 = 0x4157_5350;
const WORKSPACE_SCHEMA_VERSION: i64 = 5;
const MAX_IDENTIFIER_BYTES: usize = 512;

const PHYSICAL_SAVINGS_REASON: &str = "dry-run uses a private read-only snapshot and never deletes, checkpoints or compacts SQLite; physical savings are unknown and may be zero, partial, or offset by replay overhead";
const PINNED_EVIDENCE_REASON: &str = "pinned-evidence protection could not be verified; candidate records are unknown and ineligible";
const PINNED_EVIDENCE_PROTECTED_REASON: &str =
    "pinned-evidence storage is protected and never age-eligible";
const LOGICAL_NOTE: &str = "counts and row-payload bytes cover only scanned bounded pages; they are lower bounds when partial and are not SQLite page or filesystem savings";
const REPLAY_NOTE: &str = "materializing cleanup retains receipts, history batches, source cursors and one retired identity per removed observation, so logical removal can add replay metadata and does not guarantee disk reclamation";
const REQUEST_RECEIPTS_NOTE: &str = "ingest receipts and history batches are retained in full";
const TELEMETRY_PAYLOAD_NOTE: &str = "telemetry payload rows and native attention fields may be removed by materialization within the same cutoff";
const SCAN_PARTIAL_REASON: &str =
    "observation scan reached the bounded page limit; counts are lower-bound estimates";
const PENDING_UNKNOWN_REASON: &str = "pending-request protection could not be verified completely; candidate records are unknown and ineligible";
const SAVED_TASK_UNKNOWN_REASON: &str =
    "saved-task protection could not be verified; candidate records are unknown and ineligible";
const SAVED_TASK_UNTRACKED_REASON: &str =
    "saved-task records live in the protected workspace ledger and are never age-eligible";

const FIRST_SCAN_SQL: &str = "SELECT o.source_id, o.event_id, o.revision, o.event_digest, o.scope,
        o.session_id, o.worker_id, o.turn_id, o.operation_id, o.observed_at_unix_ns,
        o.kind_json, COALESCE(h.admitted_at_unix_ns, 0)
 FROM agenturm_observations AS o
 LEFT JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
 ORDER BY o.source_id, o.event_id, o.revision
 LIMIT ?1";

const NEXT_SCAN_SQL: &str = "SELECT o.source_id, o.event_id, o.revision, o.event_digest, o.scope,
        o.session_id, o.worker_id, o.turn_id, o.operation_id, o.observed_at_unix_ns,
        o.kind_json, COALESCE(h.admitted_at_unix_ns, 0)
 FROM agenturm_observations AS o
 LEFT JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
 WHERE (o.source_id, o.event_id, o.revision) > (?1, ?2, ?3)
 ORDER BY o.source_id, o.event_id, o.revision
 LIMIT ?4";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPreviewStatus {
    Ok,
    Missing,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionState {
    VerifiedClear,
    VerifiedPresent,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupPreviewReport {
    pub schema: &'static str,
    pub status: CleanupPreviewStatus,
    pub reason: Option<String>,
    pub dry_run: bool,
    pub read_only: bool,
    pub evaluated_at_unix_ns: Option<u64>,
    pub snapshot: CleanupSnapshotStatus,
    pub policy: CleanupPolicyStatus,
    pub protection: CleanupProtectionStatus,
    pub coverage: CleanupCoverageStatus,
    pub categories: BTreeMap<String, CategoryCleanupPreview>,
    pub logical_estimate: CleanupLogicalEstimate,
    pub physical_savings_bytes: Option<u64>,
    pub physical_savings_reason: Option<String>,
    pub replay_overhead: CleanupReplayOverhead,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupSnapshotStatus {
    pub present: Option<bool>,
    pub read_only: Option<bool>,
    pub user_version: Option<u64>,
    pub journal_mode: Option<String>,
    pub history_snapshot_id: Option<ReadSnapshot>,
    pub receipt_watermark: Option<u64>,
    pub existing_retention_cutoff_unix_ns: Option<u64>,
    pub minimum_snapshot_id: Option<ReadSnapshot>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupPolicyStatus {
    pub profile_state: ProfileState,
    pub managed: Option<bool>,
    pub profile: Option<StorageProfileKind>,
    pub version: Option<u32>,
    pub reason: Option<String>,
    pub max_bytes: Option<u64>,
    pub max_bytes_origin: Option<LimitOrigin>,
    pub limits: BTreeMap<String, PolicyCategoryStatus>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PolicyCategoryStatus {
    pub age_limit_ns: Option<u64>,
    pub cutoff_unix_ns: Option<u64>,
    pub unlimited: Option<bool>,
    pub origin: Option<LimitOrigin>,
    pub policy_applies: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupProtectionStatus {
    pub saved_tasks: ProtectionDimensionStatus,
    pub pinned_evidence: ProtectionDimensionStatus,
    pub unresolved: ProtectionDimensionStatus,
    pub complete: bool,
    pub record_protection_verified: bool,
    pub coverage_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProtectionDimensionStatus {
    pub state: ProtectionState,
    pub verified: bool,
    /// Whether records not matched by this dimension may still be eligible.
    /// Unknown protection is always ineligible.
    pub eligible: bool,
    pub matched_records: u64,
    pub observed_objects: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupCoverageStatus {
    pub complete: bool,
    pub scan_complete: bool,
    pub counts_partial: bool,
    pub protection_complete: bool,
    pub reason: Option<String>,
    pub pages_scanned: u64,
    pub records_scanned: u64,
    pub page_size: u64,
    pub max_pages: u64,
    pub max_records: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CategoryCleanupPreview {
    pub policy_applies: bool,
    pub age_limit_ns: Option<u64>,
    pub cutoff_unix_ns: Option<u64>,
    pub origin: Option<LimitOrigin>,
    pub scanned_records: u64,
    pub eligible_records: u64,
    pub protected_records: u64,
    pub unknown_protection_records: u64,
    pub retained_records: u64,
    pub eligible_row_bytes_estimate: u64,
    pub partial: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupLogicalEstimate {
    pub scanned_records: u64,
    pub eligible_records: u64,
    pub protected_records: u64,
    pub unknown_protection_records: u64,
    pub retained_records: u64,
    pub unknown_category_records: u64,
    pub eligible_row_bytes_estimate: u64,
    pub partial: bool,
    pub note: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CleanupReplayOverhead {
    pub receipts_retained: bool,
    pub request_receipts_note: &'static str,
    pub retired_identity_rows_per_eligible_record: u64,
    pub estimated_retired_identity_rows_added: u64,
    pub partial: bool,
    pub telemetry_payload_note: &'static str,
    pub note: &'static str,
}

/// Inspects one explicit existing database path without creating caller state.
/// The evaluation time is captured once at the start of this call.
pub fn inspect_cleanup_preview(path: &Path) -> CleanupPreviewReport {
    let evaluated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok());
    match evaluated_at {
        Some(evaluated_at) => inspect_cleanup_preview_at(path, evaluated_at),
        None => unavailable_report(
            CleanupPreviewStatus::Error,
            "evaluation time is unavailable",
            None,
            None,
        ),
    }
}

/// Pins an explicit evaluation time for deterministic preview contracts.
pub fn inspect_cleanup_preview_at(path: &Path, evaluated_at_unix_ns: u64) -> CleanupPreviewReport {
    if i64::try_from(evaluated_at_unix_ns).is_err() {
        return unavailable_report(
            CleanupPreviewStatus::Error,
            "evaluation time exceeds the SQLite integer range",
            Some(evaluated_at_unix_ns),
            None,
        );
    }
    let mut inspected = inspect_source(path);
    match inspected.state {
        SourceState::Missing => {
            return unavailable_report(
                CleanupPreviewStatus::Missing,
                "database path does not exist",
                Some(evaluated_at_unix_ns),
                Some(false),
            );
        }
        SourceState::Error(reason) => {
            return unavailable_report(
                CleanupPreviewStatus::Error,
                reason,
                Some(evaluated_at_unix_ns),
                None,
            );
        }
        SourceState::Regular => {}
    }
    for attempt in 0..SNAPSHOT_ATTEMPTS {
        if attempt > 0 {
            inspected = inspect_source(path);
            match inspected.state {
                SourceState::Missing => {
                    return unavailable_report(
                        CleanupPreviewStatus::Missing,
                        "database path does not exist",
                        Some(evaluated_at_unix_ns),
                        Some(false),
                    );
                }
                SourceState::Error(reason) => {
                    return unavailable_report(
                        CleanupPreviewStatus::Error,
                        reason,
                        Some(evaluated_at_unix_ns),
                        None,
                    );
                }
                SourceState::Regular => {}
            }
        }
        let Some(temp) = PrivateSnapshotDir::create() else {
            return unavailable_report(
                CleanupPreviewStatus::Error,
                "private snapshot directory is unavailable",
                Some(evaluated_at_unix_ns),
                Some(true),
            );
        };
        let snapshot_db = temp.path().join("snapshot.sqlite");
        if copy_snapshot_set(path, &snapshot_db, &inspected).is_err() {
            continue;
        }
        let Some(main_identity) = inspected.main_identity() else {
            continue;
        };
        let store = match Store::open_read_only(&snapshot_db) {
            Ok(store) => store,
            Err(error) => {
                return unavailable_report(
                    CleanupPreviewStatus::Error,
                    classify_open_error(error),
                    Some(evaluated_at_unix_ns),
                    Some(true),
                );
            }
        };
        let binding = workspace_history_binding(main_identity);
        return read_preview(&store, path, &temp, binding, evaluated_at_unix_ns);
    }
    unavailable_report(
        CleanupPreviewStatus::Error,
        "database snapshot could not be created consistently",
        Some(evaluated_at_unix_ns),
        Some(true),
    )
}

/// Run a bounded saved-policy preview without opening the live WAL or creating SHM.
pub(super) fn with_history_snapshot<T>(
    path: &Path,
    inspect: impl FnOnce(&Store) -> crate::Result<T>,
) -> crate::Result<T> {
    let temp = PrivateSnapshotDir::create().ok_or(StoreError::Invalid(
        "private snapshot directory is unavailable",
    ))?;
    let snapshot = temp.path().join("history.sqlite");
    let source = inspect_source(path);
    if !matches!(source.state, SourceState::Regular)
        || copy_snapshot_set(path, &snapshot, &source).is_err()
    {
        return Err(StoreError::Invalid(
            "cannot take a consistent history snapshot",
        ));
    }
    inspect(&Store::open_read_only(snapshot)?)
}

struct SnapshotMetadata {
    user_version: u64,
    journal_mode: String,
    history_snapshot_id: ReadSnapshot,
    receipt_watermark: u64,
    retention_cutoff_unix_ns: u64,
    minimum_snapshot_id: ReadSnapshot,
    profile_metadata: Option<String>,
}

struct PolicyPreview {
    status: CleanupPolicyStatus,
    age_limits: BTreeMap<StorageCategory, Option<u64>>,
    policy_revision: u32,
}

struct ScannedRow {
    source_id: String,
    event_id: String,
    revision: i64,
    event_digest: String,
    scope: String,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: String,
    admitted_at_unix_ns: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProtectionAnchor {
    source_id: String,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
}

impl ProtectionAnchor {
    fn matches_scope(&self, row: &ScannedRow) -> bool {
        self.source_id == row.source_id
            && self.session_id == row.session_id.as_deref().unwrap_or_default()
            && if self.worker_id.is_none() && self.turn_id.is_none() {
                true
            } else {
                row.worker_id == self.worker_id && row.turn_id == self.turn_id
            }
    }

    fn matches(&self, row: &ScannedRow) -> bool {
        self.matches_scope(row)
    }
}

fn pin_matches(pin: &PinnedEvidence, row: &ScannedRow) -> bool {
    let anchor = ProtectionAnchor {
        source_id: pin.anchor.harness_id.as_str().to_owned(),
        session_id: pin.anchor.session_id.clone(),
        worker_id: pin.anchor.worker_id.clone(),
        turn_id: pin.anchor.turn_id.clone(),
    };
    anchor.matches_scope(row)
        && pin.event_id == row.event_id
        && i64::from(pin.revision) == row.revision
}

struct SavedTaskLoad {
    dimension: ProtectionDimensionStatus,
    anchors: Vec<ProtectionAnchor>,
    pinned_dimension: ProtectionDimensionStatus,
    pins: Vec<PinnedEvidence>,
}

struct PendingLoad {
    dimension: ProtectionDimensionStatus,
    sessions: BTreeSet<(String, String)>,
}

fn read_preview(
    store: &Store,
    source_db: &Path,
    temp: &PrivateSnapshotDir,
    workspace_binding: [u8; 32],
    evaluated_at_unix_ns: u64,
) -> CleanupPreviewReport {
    let metadata = match load_snapshot_metadata(store) {
        Ok(metadata) => metadata,
        Err(()) => {
            return unavailable_report(
                CleanupPreviewStatus::Error,
                "database could not be read in read-only mode",
                Some(evaluated_at_unix_ns),
                Some(true),
            );
        }
    };
    let policy = build_policy(
        metadata.profile_metadata.as_deref(),
        evaluated_at_unix_ns,
        metadata.retention_cutoff_unix_ns,
    );
    let Ok(plan_context) = RetentionPlanContext::new(
        evaluated_at_unix_ns,
        policy.policy_revision,
        metadata.retention_cutoff_unix_ns,
        metadata.history_snapshot_id,
        policy.age_limits.clone(),
    ) else {
        return unavailable_report(
            CleanupPreviewStatus::Error,
            "retention eligibility context is outside the supported clock range",
            Some(evaluated_at_unix_ns),
            Some(true),
        );
    };
    let Ok(fact_snapshot) = read_retention_fact_snapshot(&store.connection) else {
        return unavailable_report(
            CleanupPreviewStatus::Error,
            "retention protection and aggregation facts could not be verified",
            Some(evaluated_at_unix_ns),
            Some(true),
        );
    };
    let mut categories = initial_categories(&policy);
    let pending = load_pending_protection(store, metadata.history_snapshot_id);
    let expected_history_identity = store.history_identity().ok();
    let saved_tasks = load_saved_task_protection(
        &suffixed(source_db, ".workspace.sqlite"),
        temp,
        workspace_binding,
        expected_history_identity.as_deref(),
    );
    let mut saved_dimension = saved_tasks.dimension;
    let mut pinned_dimension = saved_tasks.pinned_dimension;
    let pins = saved_tasks.pins;
    let mut unresolved_dimension = pending.dimension;
    let record_protection_verified =
        saved_dimension.verified && unresolved_dimension.verified && pinned_dimension.verified;
    let protection_complete = record_protection_verified;
    let protection_reason = if !saved_dimension.verified {
        SAVED_TASK_UNKNOWN_REASON.to_owned()
    } else if !unresolved_dimension.verified {
        PENDING_UNKNOWN_REASON.to_owned()
    } else if !pinned_dimension.verified {
        PINNED_EVIDENCE_REASON.to_owned()
    } else {
        "saved-task, unresolved-request, and pinned-evidence protection were verified".to_owned()
    };

    let scan_result = match scan_observations(store) {
        Ok(result) => result,
        Err(()) => {
            return unavailable_report(
                CleanupPreviewStatus::Error,
                "database could not be read in read-only mode",
                Some(evaluated_at_unix_ns),
                Some(true),
            );
        }
    };
    let partial = scan_result.truncated;
    let mut totals = ScanTotals::default();
    let pending_sessions = pending.sessions;
    for row in scan_result.rows {
        let row_bytes = encoded_row_bytes(&row);
        let scope = match row.scope.as_str() {
            "session" => StoredScope::Session,
            "source" => StoredScope::Source,
            _ => {
                totals.unknown_category_records += 1;
                continue;
            }
        };
        let Ok(kind) = serde_json::from_str::<ObservationKind>(&row.kind_json) else {
            totals.unknown_category_records += 1;
            continue;
        };
        let Some(category) = category_for_kind(&kind) else {
            totals.unknown_category_records += 1;
            continue;
        };
        let (Ok(revision), Ok(observed_at_u64)) = (
            u32::try_from(row.revision),
            u64::try_from(row.observed_at_unix_ns),
        ) else {
            totals.unknown_category_records += 1;
            continue;
        };
        let observation = StoredObservation {
            event_id: row.event_id.clone(),
            revision,
            identity: ObservationIdentity {
                scope,
                session_id: row.session_id.clone(),
                worker_id: row.worker_id.clone(),
                turn_id: row.turn_id.clone(),
                operation_id: row.operation_id.clone(),
            },
            observed_at_unix_ns: observed_at_u64,
            kind,
        };
        let matched_saved = saved_tasks
            .anchors
            .iter()
            .any(|anchor| anchor.matches(&row));
        let matched_pending = row.session_id.as_ref().is_some_and(|session| {
            pending_sessions.contains(&(row.source_id.clone(), session.clone()))
        });
        let matched_pin = pins.iter().any(|pin| pin_matches(pin, &row));
        let protection = if matched_saved {
            RetentionProtection::Protected(ProtectionKind::SavedTask)
        } else if matched_pending {
            RetentionProtection::Protected(ProtectionKind::PendingRequest)
        } else if matched_pin {
            RetentionProtection::Protected(ProtectionKind::PinnedEvidence)
        } else if record_protection_verified {
            RetentionProtection::Clear
        } else {
            RetentionProtection::Unresolved
        };
        let active_turn = row
            .session_id
            .as_deref()
            .is_some_and(|session| fact_snapshot.active_session(&row.source_id, session));
        let aggregate_complete =
            fact_snapshot.aggregate_complete(&row.source_id, row.session_id.as_deref());
        let summary_coverage_complete =
            fact_snapshot.summary_coverage_complete(&row.source_id, row.session_id.as_deref());
        let candidate = RetentionCandidate {
            category,
            age: RetentionAge::from_observation(
                &observation,
                row.observed_at_unix_ns,
                row.admitted_at_unix_ns,
            ),
            estimated_bytes: row_bytes,
            protection,
            active_turn,
            mandatory_replay_key: false,
            aggregate_complete,
            summary_coverage_complete,
            compression_eligible: false,
        };
        let Ok(plan) = classify_bounded(&plan_context, std::slice::from_ref(&candidate), 1) else {
            totals.unknown_category_records += 1;
            continue;
        };
        let Some(decision) = plan.decisions.first() else {
            totals.unknown_category_records += 1;
            continue;
        };
        let Some(category_preview) = categories.get_mut(category.as_str()) else {
            totals.unknown_category_records += 1;
            continue;
        };
        totals.scanned_records += 1;
        category_preview.scanned_records += 1;
        if record_protection_verified {
            if matched_saved {
                saved_dimension.matched_records += 1;
            }
            if matched_pending {
                unresolved_dimension.matched_records += 1;
            }
            if matched_pin {
                pinned_dimension.matched_records += 1;
            }
        }
        match decision.disposition {
            RetentionDisposition::Protected(
                ProtectionKind::SavedTask
                | ProtectionKind::PendingRequest
                | ProtectionKind::PinnedEvidence,
            ) => {
                category_preview.protected_records += 1;
                totals.protected_records += 1;
            }
            RetentionDisposition::UnresolvedProtection => {
                category_preview.unknown_protection_records += 1;
                totals.unknown_protection_records += 1;
            }
            RetentionDisposition::EligibleExpiration => {
                category_preview.eligible_records += 1;
                category_preview.eligible_row_bytes_estimate = category_preview
                    .eligible_row_bytes_estimate
                    .saturating_add(row_bytes);
                totals.eligible_records += 1;
                totals.eligible_row_bytes_estimate =
                    totals.eligible_row_bytes_estimate.saturating_add(row_bytes);
            }
            RetentionDisposition::Active
            | RetentionDisposition::MandatoryReplay
            | RetentionDisposition::NeedsVerifiedAggregation
            | RetentionDisposition::EligibleCompression
            | RetentionDisposition::Retain => {
                category_preview.retained_records += 1;
                totals.retained_records += 1;
            }
        }
    }
    for category in categories.values_mut() {
        category.partial = partial;
    }
    let coverage_reason = if partial {
        Some(SCAN_PARTIAL_REASON.to_owned())
    } else if !protection_complete {
        Some(protection_reason.clone())
    } else {
        None
    };
    let protection = CleanupProtectionStatus {
        saved_tasks: saved_dimension,
        pinned_evidence: pinned_dimension,
        unresolved: unresolved_dimension,
        complete: protection_complete,
        record_protection_verified,
        coverage_reason: (!protection_complete).then(|| protection_reason.clone()),
    };
    let coverage = CleanupCoverageStatus {
        complete: !partial && protection_complete,
        scan_complete: !partial,
        counts_partial: partial,
        protection_complete,
        reason: coverage_reason,
        pages_scanned: scan_result.pages_scanned,
        records_scanned: totals.scanned_records,
        page_size: CLEANUP_PREVIEW_PAGE_SIZE as u64,
        max_pages: CLEANUP_PREVIEW_MAX_PAGES as u64,
        max_records: CLEANUP_PREVIEW_MAX_RECORDS as u64,
        truncated: partial,
    };
    let minimum_snapshot_id = metadata.minimum_snapshot_id;
    let snapshot = CleanupSnapshotStatus {
        present: Some(true),
        read_only: Some(true),
        user_version: Some(metadata.user_version),
        journal_mode: Some(metadata.journal_mode),
        history_snapshot_id: Some(metadata.history_snapshot_id),
        receipt_watermark: Some(metadata.receipt_watermark),
        existing_retention_cutoff_unix_ns: Some(metadata.retention_cutoff_unix_ns),
        minimum_snapshot_id: Some(minimum_snapshot_id),
        reason: None,
    };
    CleanupPreviewReport {
        schema: CLEANUP_PREVIEW_SCHEMA,
        status: CleanupPreviewStatus::Ok,
        reason: None,
        dry_run: true,
        read_only: true,
        evaluated_at_unix_ns: Some(evaluated_at_unix_ns),
        snapshot,
        policy: policy.status,
        protection,
        coverage,
        categories,
        logical_estimate: CleanupLogicalEstimate {
            scanned_records: totals.scanned_records,
            eligible_records: totals.eligible_records,
            protected_records: totals.protected_records,
            unknown_protection_records: totals.unknown_protection_records,
            retained_records: totals.retained_records,
            unknown_category_records: totals.unknown_category_records,
            eligible_row_bytes_estimate: totals.eligible_row_bytes_estimate,
            partial,
            note: LOGICAL_NOTE,
        },
        physical_savings_bytes: None,
        physical_savings_reason: Some(PHYSICAL_SAVINGS_REASON.to_owned()),
        replay_overhead: CleanupReplayOverhead {
            receipts_retained: true,
            request_receipts_note: REQUEST_RECEIPTS_NOTE,
            retired_identity_rows_per_eligible_record: 1,
            estimated_retired_identity_rows_added: totals.eligible_records,
            partial,
            telemetry_payload_note: TELEMETRY_PAYLOAD_NOTE,
            note: REPLAY_NOTE,
        },
    }
}

#[derive(Default)]
struct ScanTotals {
    scanned_records: u64,
    eligible_records: u64,
    protected_records: u64,
    unknown_protection_records: u64,
    retained_records: u64,
    unknown_category_records: u64,
    eligible_row_bytes_estimate: u64,
}

struct ScanResult {
    rows: Vec<ScannedRow>,
    pages_scanned: u64,
    truncated: bool,
}

fn scan_observations(store: &Store) -> Result<ScanResult, ()> {
    let transaction = store.connection.unchecked_transaction().map_err(|_| ())?;
    let mut rows = Vec::new();
    let mut pages_scanned = 0u64;
    let mut truncated = false;
    let mut cursor: Option<(String, String, i64)> = None;
    for _ in 0..CLEANUP_PREVIEW_MAX_PAGES {
        let mut page = Vec::new();
        if let Some((source, event, revision)) = &cursor {
            let mut statement = transaction.prepare(NEXT_SCAN_SQL).map_err(|_| ())?;
            let mapped = statement
                .query_map(
                    params![source, event, revision, CLEANUP_PREVIEW_PAGE_SIZE as i64],
                    read_scanned_row,
                )
                .map_err(|_| ())?;
            for row in mapped {
                page.push(row.map_err(|_| ())?);
            }
        } else {
            let mut statement = transaction.prepare(FIRST_SCAN_SQL).map_err(|_| ())?;
            let mapped = statement
                .query_map(params![CLEANUP_PREVIEW_PAGE_SIZE as i64], read_scanned_row)
                .map_err(|_| ())?;
            for row in mapped {
                page.push(row.map_err(|_| ())?);
            }
        }
        if page.is_empty() {
            break;
        }
        pages_scanned += 1;
        let full_page = page.len() == CLEANUP_PREVIEW_PAGE_SIZE;
        if let Some(last) = page.last() {
            cursor = Some((last.source_id.clone(), last.event_id.clone(), last.revision));
        }
        rows.extend(page);
        if !full_page {
            break;
        }
        if pages_scanned as usize == CLEANUP_PREVIEW_MAX_PAGES {
            // A full final page may have more rows beyond the bound.
            truncated = true;
            break;
        }
    }
    Ok(ScanResult {
        rows,
        pages_scanned,
        truncated,
    })
}

fn read_scanned_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ScannedRow> {
    Ok(ScannedRow {
        source_id: row.get(0)?,
        event_id: row.get(1)?,
        revision: row.get(2)?,
        event_digest: row.get(3)?,
        scope: row.get(4)?,
        session_id: row.get(5)?,
        worker_id: row.get(6)?,
        turn_id: row.get(7)?,
        operation_id: row.get(8)?,
        observed_at_unix_ns: row.get(9)?,
        kind_json: row.get(10)?,
        admitted_at_unix_ns: row.get(11)?,
    })
}

fn encoded_row_bytes(row: &ScannedRow) -> u64 {
    let mut bytes = row.source_id.len()
        + row.event_id.len()
        + row.event_digest.len()
        + row.scope.len()
        + row.kind_json.len();
    for value in [
        row.session_id.as_deref(),
        row.worker_id.as_deref(),
        row.turn_id.as_deref(),
        row.operation_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        bytes = bytes.saturating_add(value.len());
    }
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn category_for_kind(kind: &ObservationKind) -> Option<StorageCategory> {
    crate::retention_plan::retention_category_for_kind(kind)
}

fn load_snapshot_metadata(store: &Store) -> Result<SnapshotMetadata, ()> {
    let transaction = store.connection.unchecked_transaction().map_err(|_| ())?;
    let user_version: i64 = transaction
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| ())?;
    let journal_mode: String = transaction
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|_| ())?;
    let (history_snapshot_id, watermark) =
        crate::retention::resolve_read_snapshot(&transaction, None).map_err(|_| ())?;
    let state = crate::retention::read_state(&transaction).map_err(|_| ())?;
    let incarnation = crate::retention::read_incarnation(&transaction).map_err(|_| ())?;
    let profile_metadata = transaction
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [STORAGE_PROFILE_METADATA_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| ())?;
    drop(transaction);
    let minimum_snapshot_id = ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation);
    Ok(SnapshotMetadata {
        user_version: u64::try_from(user_version).map_err(|_| ())?,
        journal_mode: journal_mode.to_ascii_lowercase(),
        history_snapshot_id,
        receipt_watermark: u64::try_from(watermark).map_err(|_| ())?,
        retention_cutoff_unix_ns: u64::try_from(state.cutoff_unix_ns).map_err(|_| ())?,
        minimum_snapshot_id,
        profile_metadata,
    })
}

fn build_policy(
    metadata: Option<&str>,
    evaluated_at_unix_ns: u64,
    applied_cutoff_unix_ns: u64,
) -> PolicyPreview {
    let mut limits = BTreeMap::new();
    let mut age_limits = BTreeMap::new();
    match StorageProfile::resolve_metadata(metadata, StoreLifecycle::ExistingHistory) {
        Ok(effective) => {
            let (profile_state, managed, reason) = if metadata.is_none() {
                (
                    ProfileState::LegacyUnmanaged,
                    Some(false),
                    Some(
                        "no storage profile metadata; legacy history remains unlimited".to_owned(),
                    ),
                )
            } else {
                (ProfileState::ProfileSelected, Some(true), None)
            };
            for category in StorageCategory::ALL {
                let limit = effective.limit_for(category);
                if category.is_protected() {
                    let reason = if category == StorageCategory::PinnedEvidence {
                        PINNED_EVIDENCE_PROTECTED_REASON.to_owned()
                    } else {
                        SAVED_TASK_UNTRACKED_REASON.to_owned()
                    };
                    limits.insert(
                        category.as_str().to_owned(),
                        PolicyCategoryStatus {
                            age_limit_ns: None,
                            cutoff_unix_ns: None,
                            unlimited: Some(true),
                            origin: Some(LimitOrigin::Protected),
                            policy_applies: false,
                            reason: Some(reason),
                        },
                    );
                    age_limits.insert(category, None);
                } else if let Some(age_limit_ns) = limit.value {
                    let cutoff_unix_ns = evaluated_at_unix_ns
                        .saturating_sub(age_limit_ns)
                        .max(applied_cutoff_unix_ns);
                    limits.insert(
                        category.as_str().to_owned(),
                        PolicyCategoryStatus {
                            age_limit_ns: Some(age_limit_ns),
                            cutoff_unix_ns: Some(cutoff_unix_ns),
                            unlimited: Some(false),
                            origin: Some(limit.origin),
                            policy_applies: true,
                            reason: None,
                        },
                    );
                    age_limits.insert(category, Some(age_limit_ns));
                } else {
                    limits.insert(
                        category.as_str().to_owned(),
                        PolicyCategoryStatus {
                            age_limit_ns: None,
                            cutoff_unix_ns: None,
                            unlimited: Some(true),
                            origin: Some(limit.origin),
                            policy_applies: false,
                            reason: Some(limit_none_reason(limit.origin)),
                        },
                    );
                    age_limits.insert(category, None);
                }
            }
            PolicyPreview {
                status: CleanupPolicyStatus {
                    profile_state,
                    managed,
                    profile: effective.profile,
                    version: Some(effective.version),
                    reason,
                    max_bytes: effective.max_bytes.value,
                    max_bytes_origin: Some(effective.max_bytes.origin),
                    limits,
                },
                age_limits,
                policy_revision: effective.version,
            }
        }
        Err(_) => {
            let reason = "stored storage profile metadata is invalid".to_owned();
            for category in StorageCategory::ALL {
                limits.insert(
                    category.as_str().to_owned(),
                    PolicyCategoryStatus {
                        age_limit_ns: None,
                        cutoff_unix_ns: None,
                        unlimited: None,
                        origin: None,
                        policy_applies: false,
                        reason: Some(reason.clone()),
                    },
                );
                age_limits.insert(category, None);
            }
            PolicyPreview {
                status: CleanupPolicyStatus {
                    profile_state: ProfileState::Invalid,
                    managed: None,
                    profile: None,
                    version: None,
                    reason: Some(reason),
                    max_bytes: None,
                    max_bytes_origin: None,
                    limits,
                },
                age_limits,
                policy_revision: 0,
            }
        }
    }
}

fn limit_none_reason(origin: LimitOrigin) -> String {
    match origin {
        LimitOrigin::Profile => "selected profile leaves this limit unlimited".into(),
        LimitOrigin::Override => "explicit override selects unlimited".into(),
        LimitOrigin::Legacy => "legacy unmanaged history remains unlimited".into(),
        LimitOrigin::Default => "new managed store has no qualified profile yet".into(),
        LimitOrigin::Protected => "protected categories are never age-eligible".into(),
    }
}

fn initial_categories(policy: &PolicyPreview) -> BTreeMap<String, CategoryCleanupPreview> {
    let mut categories = BTreeMap::new();
    for category in StorageCategory::ALL {
        let limit = &policy.status.limits[category.as_str()];
        let reason = if category == StorageCategory::SavedTasks {
            Some(SAVED_TASK_UNTRACKED_REASON.to_owned())
        } else if category == StorageCategory::PinnedEvidence {
            Some(PINNED_EVIDENCE_PROTECTED_REASON.to_owned())
        } else {
            limit.reason.clone()
        };
        categories.insert(
            category.as_str().to_owned(),
            CategoryCleanupPreview {
                policy_applies: limit.policy_applies,
                age_limit_ns: limit.age_limit_ns,
                cutoff_unix_ns: limit.cutoff_unix_ns,
                origin: limit.origin,
                scanned_records: 0,
                eligible_records: 0,
                protected_records: 0,
                unknown_protection_records: 0,
                retained_records: 0,
                eligible_row_bytes_estimate: 0,
                partial: false,
                reason,
            },
        );
    }
    categories
}

fn load_pending_protection(store: &Store, snapshot: ReadSnapshot) -> PendingLoad {
    let mut sessions = BTreeSet::new();
    let mut after = None;
    let mut observed_objects = 0u64;
    for _ in 0..PENDING_MAX_PAGES {
        let query = RequestQuery {
            source_id: None,
            session_id: None,
            snapshot_id: Some(snapshot),
            after: after.clone(),
            limit: PENDING_PAGE_LIMIT,
        };
        let page = match store.query_pending_requests(&query, None) {
            Ok(Some(page)) => page,
            Ok(None) | Err(_) => {
                return PendingLoad {
                    dimension: unknown_dimension(PENDING_UNKNOWN_REASON),
                    sessions: BTreeSet::new(),
                };
            }
        };
        if page.snapshot_id != snapshot || page.partial {
            return PendingLoad {
                dimension: unknown_dimension(PENDING_UNKNOWN_REASON),
                sessions: BTreeSet::new(),
            };
        }
        for row in &page.pending {
            sessions.insert((
                row.owner.harness_id.as_str().to_owned(),
                row.owner.session_id.clone(),
            ));
            observed_objects += 1;
        }
        if let Some(next) = page.next {
            after = Some(next);
        } else {
            let state = if observed_objects == 0 {
                ProtectionState::VerifiedClear
            } else {
                ProtectionState::VerifiedPresent
            };
            return PendingLoad {
                dimension: ProtectionDimensionStatus {
                    state,
                    verified: true,
                    eligible: true,
                    matched_records: 0,
                    observed_objects: Some(observed_objects),
                    reason: None,
                },
                sessions,
            };
        }
    }
    PendingLoad {
        dimension: unknown_dimension(PENDING_UNKNOWN_REASON),
        sessions: BTreeSet::new(),
    }
}

fn load_saved_task_protection(
    source_sidecar: &Path,
    temp: &PrivateSnapshotDir,
    binding: [u8; 32],
    expected_history_identity: Option<&str>,
) -> SavedTaskLoad {
    let mut snapshot_path = None;
    for attempt in 0..SNAPSHOT_ATTEMPTS {
        let inspected = inspect_source(source_sidecar);
        match inspected.state {
            SourceState::Missing => {
                return SavedTaskLoad {
                    dimension: ProtectionDimensionStatus {
                        state: ProtectionState::VerifiedClear,
                        verified: true,
                        eligible: true,
                        matched_records: 0,
                        observed_objects: Some(0),
                        reason: None,
                    },
                    anchors: Vec::new(),
                    pinned_dimension: unknown_dimension(PINNED_EVIDENCE_REASON),
                    pins: Vec::new(),
                };
            }
            SourceState::Error(_) => {
                return SavedTaskLoad {
                    dimension: unknown_dimension(SAVED_TASK_UNKNOWN_REASON),
                    anchors: Vec::new(),
                    pinned_dimension: unknown_dimension(PINNED_EVIDENCE_REASON),
                    pins: Vec::new(),
                };
            }
            SourceState::Regular => {}
        }
        let destination = temp.path().join(format!("workspace-{attempt}.sqlite"));
        if copy_snapshot_set(source_sidecar, &destination, &inspected).is_ok() {
            snapshot_path = Some(destination);
            break;
        }
    }
    let Some(snapshot_path) = snapshot_path else {
        return SavedTaskLoad {
            dimension: unknown_dimension(SAVED_TASK_UNKNOWN_REASON),
            anchors: Vec::new(),
            pinned_dimension: unknown_dimension(PINNED_EVIDENCE_REASON),
            pins: Vec::new(),
        };
    };
    match read_workspace_snapshot(&snapshot_path, binding, expected_history_identity) {
        Ok((task_count, anchors, pinned)) => {
            let state = if task_count == 0 {
                ProtectionState::VerifiedClear
            } else {
                ProtectionState::VerifiedPresent
            };
            let (pinned_dimension, pins) = match pinned {
                Ok(pins) => {
                    let state = if pins.is_empty() {
                        ProtectionState::VerifiedClear
                    } else {
                        ProtectionState::VerifiedPresent
                    };
                    (
                        ProtectionDimensionStatus {
                            state,
                            verified: true,
                            eligible: true,
                            matched_records: 0,
                            observed_objects: Some(pins.len() as u64),
                            reason: None,
                        },
                        pins,
                    )
                }
                Err(()) => (unknown_dimension(PINNED_EVIDENCE_REASON), Vec::new()),
            };
            SavedTaskLoad {
                dimension: ProtectionDimensionStatus {
                    state,
                    verified: true,
                    eligible: true,
                    matched_records: 0,
                    observed_objects: Some(task_count),
                    reason: None,
                },
                anchors,
                pinned_dimension,
                pins,
            }
        }
        Err(()) => SavedTaskLoad {
            dimension: unknown_dimension(SAVED_TASK_UNKNOWN_REASON),
            anchors: Vec::new(),
            pinned_dimension: unknown_dimension(PINNED_EVIDENCE_REASON),
            pins: Vec::new(),
        },
    }
}

/// Loads sidecar saved-task and pinned-evidence protection for the writer.
/// Fails closed when the sidecar cannot be verified or its identity mismatches.
pub(crate) fn load_writer_protection(
    database: &Path,
    expected_history_identity: &str,
) -> Result<
    (
        Vec<crate::retention_plan::RetentionAnchor>,
        Vec<PinnedEvidence>,
    ),
    (),
> {
    let inspected = inspect_source(database);
    if !matches!(inspected.state, SourceState::Regular) {
        return Err(());
    }
    let identity = inspected.main_identity().ok_or(())?;
    let binding = workspace_history_binding(identity);
    let temp = PrivateSnapshotDir::create().ok_or(())?;
    let loaded = load_saved_task_protection(
        &suffixed(database, ".workspace.sqlite"),
        &temp,
        binding,
        Some(expected_history_identity),
    );
    if !loaded.dimension.verified || !loaded.pinned_dimension.verified {
        return Err(());
    }
    Ok((retention_anchors(loaded.anchors), loaded.pins))
}

fn retention_anchors(
    anchors: Vec<ProtectionAnchor>,
) -> Vec<crate::retention_plan::RetentionAnchor> {
    anchors
        .into_iter()
        .map(|anchor| crate::retention_plan::RetentionAnchor {
            source_id: anchor.source_id,
            session_id: anchor.session_id,
            worker_id: anchor.worker_id,
            turn_id: anchor.turn_id,
        })
        .collect()
}

/// Read from the reserved workspace transaction itself, not another file
/// descriptor that could release process-scoped SQLite locks when closed.
pub(super) fn locked_protection(
    workspace: &rusqlite::Transaction<'_>,
    binding: [u8; 32],
    history: &rusqlite::Transaction<'_>,
) -> crate::Result<crate::retention_plan::RetentionProtectionSnapshot> {
    let identity = crate::read_history_identity(history)?;
    let (_, anchors, pins) = read_workspace_connection(workspace, binding, Some(&identity))
        .map_err(|_| StoreError::Invalid("workspace protection could not be verified"))?;
    Ok(crate::retention_plan::RetentionProtectionSnapshot {
        saved_anchors: retention_anchors(anchors),
        pending_sessions: crate::retention_plan::load_writer_pending_sessions(history)?,
        pins: pins.map_err(|_| StoreError::Invalid("pinned evidence could not be verified"))?,
        verified: true,
    })
}

type WorkspaceSnapshotRead = (u64, Vec<ProtectionAnchor>, Result<Vec<PinnedEvidence>, ()>);

fn read_workspace_snapshot(
    path: &Path,
    binding: [u8; 32],
    expected_history_identity: Option<&str>,
) -> Result<WorkspaceSnapshotRead, ()> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| ())?;
    read_workspace_connection(&connection, binding, expected_history_identity)
}

fn read_workspace_connection(
    connection: &Connection,
    binding: [u8; 32],
    expected_history_identity: Option<&str>,
) -> Result<WorkspaceSnapshotRead, ()> {
    let application_id: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|_| ())?;
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| ())?;
    if application_id != WORKSPACE_APPLICATION_ID
        || !(1..=WORKSPACE_SCHEMA_VERSION).contains(&version)
    {
        return Err(());
    }
    let mut task_count = 0u64;
    let mut anchors = Vec::new();
    let mut last_task_id = 0i64;
    let mut pages = 0usize;
    loop {
        let page = if version == 1 {
            let mut statement = connection
                .prepare(
                    "SELECT id, source_id, session_id, worker_id, turn_id
                     FROM agenturm_saved_tasks
                     WHERE history_binding = ?1 AND id > ?2
                     ORDER BY id LIMIT 65",
                )
                .map_err(|_| ())?;
            let mapped = statement
                .query_map(params![binding.as_slice(), last_task_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(|_| ())?;
            let mut page = Vec::new();
            for row in mapped {
                page.push(row.map_err(|_| ())?);
            }
            page
        } else {
            let mut statement = connection
                .prepare(
                    "SELECT id, NULL, NULL, NULL, NULL
                     FROM agenturm_saved_tasks
                     WHERE history_binding = ?1 AND id > ?2
                     ORDER BY id LIMIT 65",
                )
                .map_err(|_| ())?;
            let mapped = statement
                .query_map(params![binding.as_slice(), last_task_id], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(|_| ())?;
            let mut page = Vec::new();
            for row in mapped {
                page.push(row.map_err(|_| ())?);
            }
            page
        };
        pages += 1;
        if page.is_empty() {
            break;
        }
        let has_more = page.len() > PROTECTION_PAGE_SIZE;
        for (id, source, session, worker, turn) in page.into_iter().take(PROTECTION_PAGE_SIZE) {
            if id <= 0 || id <= last_task_id {
                return Err(());
            }
            last_task_id = id;
            task_count += 1;
            if version == 1 {
                let anchor = build_anchor(source, session, worker, turn)?;
                if let Some(anchor) = anchor {
                    anchors.push(anchor);
                }
            }
        }
        if !has_more {
            break;
        }
        if pages >= PROTECTION_MAX_PAGES {
            return Err(());
        }
    }
    if version >= 2 {
        let mut last_key: Option<(i64, i64)> = None;
        let mut pages = 0usize;
        loop {
            let mut statement = connection
                .prepare(
                    "SELECT l.task_id, l.id, l.source_id, l.session_id, l.worker_key, l.turn_key
                     FROM agenturm_task_links AS l
                     JOIN agenturm_saved_tasks AS t ON t.id = l.task_id
                     WHERE t.history_binding = ?1
                       AND (?2 IS NULL OR (l.task_id, l.id) > (?2, ?3))
                     ORDER BY l.task_id, l.id
                     LIMIT 65",
                )
                .map_err(|_| ())?;
            let (after_task, after_link) = last_key.unwrap_or((0, 0));
            let mapped = statement
                .query_map(
                    params![binding.as_slice(), last_key.map(|_| after_task), after_link],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                )
                .map_err(|_| ())?;
            let mut page = Vec::new();
            for row in mapped {
                page.push(row.map_err(|_| ())?);
            }
            pages += 1;
            if page.is_empty() {
                break;
            }
            let has_more = page.len() > PROTECTION_PAGE_SIZE;
            for (task_id, link_id, source, session, worker, turn) in
                page.into_iter().take(PROTECTION_PAGE_SIZE)
            {
                if task_id <= 0 || link_id <= 0 {
                    return Err(());
                }
                last_key = Some((task_id, link_id));
                let worker = (!worker.is_empty()).then_some(worker);
                let turn = (!turn.is_empty()).then_some(turn);
                let anchor = build_anchor(Some(source), Some(session), worker, turn)?;
                if let Some(anchor) = anchor {
                    anchors.push(anchor);
                }
            }
            if !has_more {
                break;
            }
            if pages >= PROTECTION_MAX_PAGES {
                return Err(());
            }
        }
    }
    let pins = match expected_history_identity {
        Some(identity) => {
            crate::evidence_protection::read_snapshot_evidence_pins(connection, identity)
                .map_err(|_| ())
        }
        None => Err(()),
    };
    Ok((task_count, anchors, pins))
}

fn build_anchor(
    source: Option<String>,
    session: Option<String>,
    worker: Option<String>,
    turn: Option<String>,
) -> Result<Option<ProtectionAnchor>, ()> {
    let (Some(source), Some(session)) = (source, session) else {
        return Ok(None);
    };
    if !valid_identifier(&source)
        || agenturm_kernel::ExtensionId::parse(&source).is_err()
        || !valid_identifier(&session)
    {
        return Err(());
    }
    if let Some(worker) = worker.as_deref()
        && !valid_identifier(worker)
    {
        return Err(());
    }
    if let Some(turn) = turn.as_deref()
        && !valid_identifier(turn)
    {
        return Err(());
    }
    if worker.is_some() && turn.is_none() {
        return Err(());
    }
    Ok(Some(ProtectionAnchor {
        source_id: source,
        session_id: session,
        worker_id: worker,
        turn_id: turn,
    }))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_IDENTIFIER_BYTES && !value.chars().any(char::is_control)
}

fn unknown_dimension(reason: &str) -> ProtectionDimensionStatus {
    ProtectionDimensionStatus {
        state: ProtectionState::Unknown,
        verified: false,
        eligible: false,
        matched_records: 0,
        observed_objects: None,
        reason: Some(reason.to_owned()),
    }
}

fn classify_open_error(error: StoreError) -> &'static str {
    match error {
        StoreError::UnsupportedSchema(_) => "database schema version is not supported",
        StoreError::UnrecognizedDatabase => "database is not a recognized Agenturm store",
        _ => "database could not be read in read-only mode",
    }
}

fn unavailable_report(
    status: CleanupPreviewStatus,
    reason: &str,
    evaluated_at_unix_ns: Option<u64>,
    present: Option<bool>,
) -> CleanupPreviewReport {
    let reason = reason.to_owned();
    let mut limits = BTreeMap::new();
    for category in StorageCategory::ALL {
        limits.insert(
            category.as_str().to_owned(),
            PolicyCategoryStatus {
                age_limit_ns: None,
                cutoff_unix_ns: None,
                unlimited: None,
                origin: None,
                policy_applies: false,
                reason: Some(reason.clone()),
            },
        );
    }
    let unavailable_dimension = unknown_dimension(&reason);
    let mut categories = BTreeMap::new();
    for category in StorageCategory::ALL {
        let origin = if category.is_protected() {
            LimitOrigin::Protected
        } else {
            LimitOrigin::Default
        };
        categories.insert(
            category.as_str().to_owned(),
            CategoryCleanupPreview {
                policy_applies: false,
                age_limit_ns: None,
                cutoff_unix_ns: None,
                origin: Some(origin),
                scanned_records: 0,
                eligible_records: 0,
                protected_records: 0,
                unknown_protection_records: 0,
                retained_records: 0,
                eligible_row_bytes_estimate: 0,
                partial: true,
                reason: Some(reason.clone()),
            },
        );
    }
    CleanupPreviewReport {
        schema: CLEANUP_PREVIEW_SCHEMA,
        status,
        reason: Some(reason.clone()),
        dry_run: true,
        read_only: true,
        evaluated_at_unix_ns,
        snapshot: CleanupSnapshotStatus {
            present,
            read_only: None,
            user_version: None,
            journal_mode: None,
            history_snapshot_id: None,
            receipt_watermark: None,
            existing_retention_cutoff_unix_ns: None,
            minimum_snapshot_id: None,
            reason: Some(reason.clone()),
        },
        policy: CleanupPolicyStatus {
            profile_state: ProfileState::Unavailable,
            managed: None,
            profile: None,
            version: None,
            reason: Some(reason.clone()),
            max_bytes: None,
            max_bytes_origin: None,
            limits,
        },
        protection: CleanupProtectionStatus {
            saved_tasks: unavailable_dimension.clone(),
            pinned_evidence: ProtectionDimensionStatus {
                state: ProtectionState::Unknown,
                verified: false,
                eligible: false,
                matched_records: 0,
                observed_objects: None,
                reason: Some(PINNED_EVIDENCE_REASON.to_owned()),
            },
            unresolved: unavailable_dimension,
            complete: false,
            record_protection_verified: false,
            coverage_reason: Some(reason.clone()),
        },
        coverage: CleanupCoverageStatus {
            complete: false,
            scan_complete: false,
            counts_partial: true,
            protection_complete: false,
            reason: Some(reason.clone()),
            pages_scanned: 0,
            records_scanned: 0,
            page_size: CLEANUP_PREVIEW_PAGE_SIZE as u64,
            max_pages: CLEANUP_PREVIEW_MAX_PAGES as u64,
            max_records: CLEANUP_PREVIEW_MAX_RECORDS as u64,
            truncated: false,
        },
        categories,
        logical_estimate: CleanupLogicalEstimate {
            scanned_records: 0,
            eligible_records: 0,
            protected_records: 0,
            unknown_protection_records: 0,
            retained_records: 0,
            unknown_category_records: 0,
            eligible_row_bytes_estimate: 0,
            partial: true,
            note: LOGICAL_NOTE,
        },
        physical_savings_bytes: None,
        physical_savings_reason: Some(format!("{reason}; physical savings are unknown")),
        replay_overhead: CleanupReplayOverhead {
            receipts_retained: true,
            request_receipts_note: REQUEST_RECEIPTS_NOTE,
            retired_identity_rows_per_eligible_record: 1,
            estimated_retired_identity_rows_added: 0,
            partial: true,
            telemetry_payload_note: TELEMETRY_PAYLOAD_NOTE,
            note: REPLAY_NOTE,
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourceState {
    Missing,
    Error(&'static str),
    Regular,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileExpectation {
    Absent,
    Present(FileIdentity),
    Error(&'static str),
}

struct SourceInspection {
    state: SourceState,
    main: FileExpectation,
    wal: FileExpectation,
    journal: FileExpectation,
}

impl SourceInspection {
    fn main_identity(&self) -> Option<FileIdentity> {
        match self.main {
            FileExpectation::Present(identity) => Some(identity),
            _ => None,
        }
    }
}

fn inspect_source(source: &Path) -> SourceInspection {
    let main = match inspect_file(source) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return SourceInspection {
                state: SourceState::Missing,
                main: FileExpectation::Absent,
                wal: FileExpectation::Absent,
                journal: FileExpectation::Absent,
            };
        }
        Err(_) => {
            return SourceInspection {
                state: SourceState::Error("database path could not be inspected"),
                main: FileExpectation::Error("database path could not be inspected"),
                wal: FileExpectation::Absent,
                journal: FileExpectation::Absent,
            };
        }
        Ok(FileInspection::NotRegular) => {
            return SourceInspection {
                state: SourceState::Error("database path is not a regular file"),
                main: FileExpectation::Error("database path is not a regular file"),
                wal: FileExpectation::Absent,
                journal: FileExpectation::Absent,
            };
        }
        Ok(FileInspection::Regular(identity)) => FileExpectation::Present(identity),
    };
    let wal = inspect_optional(&suffixed(source, "-wal"));
    let journal = inspect_optional(&suffixed(source, "-journal"));
    SourceInspection {
        state: SourceState::Regular,
        main,
        wal,
        journal,
    }
}

enum FileInspection {
    Regular(FileIdentity),
    NotRegular,
}

fn inspect_file(path: &Path) -> std::io::Result<FileInspection> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Ok(FileInspection::NotRegular);
    }
    Ok(FileInspection::Regular(FileIdentity::from_metadata(
        &metadata,
    )))
}

fn inspect_optional(path: &Path) -> FileExpectation {
    match inspect_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => FileExpectation::Absent,
        Err(_) => FileExpectation::Error("known sidecar could not be inspected"),
        Ok(FileInspection::NotRegular) => {
            FileExpectation::Error("known sidecar is not a regular file")
        }
        Ok(FileInspection::Regular(identity)) => FileExpectation::Present(identity),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    size: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<SystemTime>,
    created_nanos: Option<u128>,
}

impl FileIdentity {
    fn from_metadata(metadata: &Metadata) -> Self {
        let created_nanos = metadata.created().ok().map(|created| {
            created
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        });
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
                size: metadata.len(),
                mtime: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
                created_nanos,
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                size: metadata.len(),
                modified: metadata.modified().ok(),
                created_nanos,
            }
        }
    }
}

fn workspace_history_binding(identity: FileIdentity) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-workspace-history-v1");
    #[cfg(unix)]
    {
        hash.update(identity.dev.to_be_bytes());
        hash.update(identity.ino.to_be_bytes());
    }
    if let Some(created_nanos) = identity.created_nanos {
        hash.update(created_nanos.to_be_bytes());
    }
    hash.finalize().into()
}

struct PrivateSnapshotDir {
    path: PathBuf,
}

static SNAPSHOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl PrivateSnapshotDir {
    fn create() -> Option<Self> {
        // SQLite's read-only snapshot open uses SQLITE_OPEN_NOFOLLOW, which
        // resolves every path component with lstat and rejects symlinks.
        // Canonicalize the temporary base so platform symlinks such as
        // macOS /var -> /private/var do not invalidate the snapshot path.
        let base = fs::canonicalize(std::env::temp_dir()).ok()?;
        for _ in 0..64 {
            let sequence = SNAPSHOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let path = base.join(format!(
                "agenturm-storage-cleanup-{}-{stamp}-{sequence}",
                std::process::id()
            ));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Some(Self { path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateSnapshotDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SnapshotFailure;

fn copy_snapshot_set(
    source: &Path,
    destination: &Path,
    inspection: &SourceInspection,
) -> Result<(), SnapshotFailure> {
    if inspection.state != SourceState::Regular {
        return Err(SnapshotFailure);
    }
    let FileExpectation::Present(main_identity) = inspection.main else {
        return Err(SnapshotFailure);
    };
    copy_present(source, destination, main_identity)?;
    copy_optional(
        &suffixed(source, "-wal"),
        &suffixed(destination, "-wal"),
        inspection.wal,
    )?;
    copy_optional(
        &suffixed(source, "-journal"),
        &suffixed(destination, "-journal"),
        inspection.journal,
    )?;
    verify_source(source, inspection.main)?;
    verify_source(&suffixed(source, "-wal"), inspection.wal)?;
    verify_source(&suffixed(source, "-journal"), inspection.journal)?;
    Ok(())
}

fn copy_optional(
    source: &Path,
    destination: &Path,
    expectation: FileExpectation,
) -> Result<(), SnapshotFailure> {
    match expectation {
        FileExpectation::Absent => Ok(()),
        FileExpectation::Present(identity) => copy_present(source, destination, identity),
        FileExpectation::Error(_) => Err(SnapshotFailure),
    }
}

fn verify_source(path: &Path, expectation: FileExpectation) -> Result<(), SnapshotFailure> {
    match (expectation, inspect_optional(path)) {
        (FileExpectation::Absent, FileExpectation::Absent) => Ok(()),
        (FileExpectation::Present(expected), FileExpectation::Present(actual))
            if expected == actual =>
        {
            Ok(())
        }
        _ => Err(SnapshotFailure),
    }
}

fn copy_present(
    source: &Path,
    destination: &Path,
    expected: FileIdentity,
) -> Result<(), SnapshotFailure> {
    let mut input = open_source_read_only(source).map_err(|_| SnapshotFailure)?;
    let before = input.metadata().map_err(|_| SnapshotFailure)?;
    if !before.is_file() || FileIdentity::from_metadata(&before) != expected {
        return Err(SnapshotFailure);
    }
    let mut output = create_snapshot_file(destination).map_err(|_| SnapshotFailure)?;
    let mut buffer = vec![0u8; SNAPSHOT_CHUNK_BYTES];
    loop {
        let read = input.read(&mut buffer).map_err(|_| SnapshotFailure)?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| SnapshotFailure)?;
    }
    output.flush().map_err(|_| SnapshotFailure)?;
    let after = input.metadata().map_err(|_| SnapshotFailure)?;
    if FileIdentity::from_metadata(&after) != FileIdentity::from_metadata(&before) {
        return Err(SnapshotFailure);
    }
    let current = fs::symlink_metadata(source).map_err(|_| SnapshotFailure)?;
    if !current.is_file()
        || FileIdentity::from_metadata(&current) != FileIdentity::from_metadata(&before)
    {
        return Err(SnapshotFailure);
    }
    Ok(())
}

fn open_source_read_only(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options.open(path)
}

fn create_snapshot_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options.open(path)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut raw: OsString = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}
