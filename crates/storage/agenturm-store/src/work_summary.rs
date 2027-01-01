//! Isolated compact-v3 storage contract for provider-neutral work summaries.
//!
//! These helpers borrow the orchestrator's validated transaction. They do not
//! open, authorize, begin, commit or roll back a database transaction. Shared
//! admission/correction, retention, maintenance, grant checks and read-fence
//! integration remain owned by the orchestrator.

#![allow(dead_code)]

use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, CheckResult, CoverageReason, CoverageState, EvidenceCoverage,
    FactRef, OutcomeState, OutcomeSummary, PendingRequestSummary, RecordedLifecycle,
    ReportedChangesSummary, SourceSessionSummary, SummaryValue, TaskOrigin, TurnWorkerSummary,
    VerificationStatus, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind,
    WorkSummary,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationScope, ReadSnapshot,
    operation_lifecycle, verification_outcome,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::{self, Display, Formatter};

pub(crate) const MAX_SOURCE_ID_BYTES: usize = 96;
pub(crate) const MAX_SESSION_ID_BYTES: usize = 512;
pub(crate) const MAX_SCOPE_ID_BYTES: usize = 512;
pub(crate) const MAX_EVENT_ID_BYTES: usize = 256;
pub(crate) const MAX_SUMMARY_BYTES: usize = 1_048_576;

macro_rules! define_schema_objects {
    ($(($kind:literal, $name:literal, $sql:literal)),+ $(,)?) => {
        pub(crate) const SCHEMA_FRAGMENT: &str = concat!($($sql, ";\n\n",)+);
        pub(crate) const SCHEMA_OBJECTS: &[(&str, &str, &str)] =
            &[$(($kind, $name, $sql)),+];
    };
}

define_schema_objects!(
    (
        "table",
        "agenturm_work_summaries",
        r#"CREATE TABLE agenturm_work_summaries (
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96
            AND instr(source_id, char(0)) = 0),
    session_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
            AND instr(session_id, char(0)) = 0),
    worker_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(worker_id AS BLOB)) <= 512
            AND instr(worker_id, char(0)) = 0),
    turn_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(turn_id AS BLOB)) <= 512
            AND instr(turn_id, char(0)) = 0),
    snapshot_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(snapshot_id AS BLOB)) <= 96
            AND instr(snapshot_id, char(0)) = 0),
    history_watermark INTEGER NOT NULL
        CHECK (typeof(history_watermark) = 'integer' AND history_watermark >= 0),
    contract_version INTEGER
        CHECK (contract_version IS NULL OR contract_version = 1),
    coverage_json TEXT
        CHECK (coverage_json IS NULL OR
            (typeof(coverage_json) = 'text'
                AND length(CAST(coverage_json AS BLOB)) <= 65536)),
    summary_json TEXT
        CHECK (summary_json IS NULL OR
            (typeof(summary_json) = 'text'
                AND length(CAST(summary_json AS BLOB)) <= 1048576)),
    summary_digest BLOB
        CHECK (summary_digest IS NULL OR
            (typeof(summary_digest) = 'blob' AND length(summary_digest) = 32)),
    CHECK (
        (contract_version IS NULL AND coverage_json IS NULL
            AND summary_json IS NULL AND summary_digest IS NULL)
        OR
        (contract_version = 1 AND coverage_json IS NOT NULL
            AND summary_json IS NOT NULL AND summary_digest IS NOT NULL)
    ),
    PRIMARY KEY (source_id, session_id, worker_id, turn_id, snapshot_id)
) WITHOUT ROWID"#
    ),
    (
        "index",
        "agenturm_work_summaries_by_snapshot",
        r#"CREATE INDEX agenturm_work_summaries_by_snapshot
    ON agenturm_work_summaries (snapshot_id, history_watermark)
    WHERE snapshot_id <> ''"#
    ),
);

#[derive(Debug)]
pub(crate) enum WorkSummaryError {
    Invalid(&'static str),
    ScopeMismatch,
    FactReferenceMismatch,
    MissingWatermark,
    StaleWatermark { incoming: u64, stored: u64 },
    WatermarkConflict { watermark: u64 },
    PinnedSnapshotConflict,
    CorruptStoredSummary(&'static str),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
}

impl Display for WorkSummaryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(field) => write!(formatter, "invalid work summary {field}"),
            Self::ScopeMismatch => {
                formatter.write_str("work summary contains evidence outside its exact scope")
            }
            Self::FactReferenceMismatch => formatter
                .write_str("work summary references an unavailable or mismatched admitted fact"),
            Self::MissingWatermark => {
                formatter.write_str("work summary has no contributing history watermark")
            }
            Self::StaleWatermark { incoming, stored } => write!(
                formatter,
                "work summary watermark {incoming} is older than stored watermark {stored}"
            ),
            Self::WatermarkConflict { watermark } => write!(
                formatter,
                "different work summary content conflicts at watermark {watermark}"
            ),
            Self::PinnedSnapshotConflict => formatter.write_str(
                "a pinned work summary snapshot is immutable and already has different content",
            ),
            Self::CorruptStoredSummary(message) => {
                write!(formatter, "stored work summary is corrupt: {message}")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Serialization(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for WorkSummaryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for WorkSummaryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for WorkSummaryError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

/// Exact source/session/worker/turn scope. Optional IDs are stored as empty
/// key components; empty values are not accepted as real IDs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSummaryScopeKey {
    pub source_id: agenturm_kernel::ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // Keep the typed summary ergonomic at this trusted facade boundary.
pub enum WorkSummaryUpdate {
    Upsert(WorkSummary),
    /// A corrected scope can disappear. Keep its watermark tombstone so an
    /// older replay cannot resurrect it.
    Remove {
        scope: WorkSummaryScopeKey,
        history_watermark: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSummaryQuery {
    pub source_id: agenturm_kernel::ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkSummaryPage {
    pub summaries: Vec<WorkSummary>,
    pub coverage: EvidenceCoverage,
    pub history_watermark: Option<u64>,
    pub snapshot: ReadSnapshot,
}

/// A helper-level proof that an older pinned summary still describes the
/// requested global snapshot. This is intentionally not part of the public
/// facade result or query path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopeValidityProof {
    scope: WorkSummaryScopeKey,
    summary_snapshot: ReadSnapshot,
    requested_snapshot: ReadSnapshot,
    summary_history_watermark: u64,
    requested_history_watermark: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ScopeValidity {
    Unchanged(ScopeValidityProof),
    Changed,
    Unknown,
}

struct EncodedSummary {
    scope: WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    watermark: i64,
    summary_json: Option<String>,
    coverage_json: Option<String>,
    summary_digest: Option<Vec<u8>>,
    contract_version: Option<i64>,
}

struct StoredSummary {
    watermark: i64,
    summary_json: Option<String>,
    coverage_json: Option<String>,
    summary_digest: Option<Vec<u8>>,
    contract_version: Option<i64>,
}

/// Apply one summary update inside the caller-owned atomic transaction.
/// Corrections affecting multiple scopes call this once per scope before the
/// facade commits; any error must abort that entire transaction.
pub(crate) fn apply_summary_update_in(
    tx: &Transaction<'_>,
    update: &WorkSummaryUpdate,
) -> Result<(), WorkSummaryError> {
    let update = encode_update(update)?;
    let previous = stored_summary(tx, &update.scope, update.snapshot_id)?;
    match (previous, update.snapshot_id) {
        (None, _) => insert_summary(tx, &update),
        (Some(stored), Some(_)) => {
            if stored_matches(&stored, &update) {
                Ok(())
            } else {
                Err(WorkSummaryError::PinnedSnapshotConflict)
            }
        }
        (Some(stored), None) => {
            let stored_watermark = nonnegative(stored.watermark)?;
            let incoming_watermark = nonnegative(update.watermark)?;
            if incoming_watermark < stored_watermark {
                return Err(WorkSummaryError::StaleWatermark {
                    incoming: incoming_watermark,
                    stored: stored_watermark,
                });
            }
            if incoming_watermark == stored_watermark {
                if stored_matches(&stored, &update) {
                    return Ok(());
                }
                return Err(WorkSummaryError::WatermarkConflict {
                    watermark: incoming_watermark,
                });
            }
            replace_summary(tx, &update)
        }
    }
}

/// Read only the exact pinned source/session/worker/turn snapshot from the
/// caller's read transaction. Authorization and retention-floor checks belong
/// to the public facade in this same read fence; this helper never falls back
/// to an unpinned/current summary.
pub(crate) fn query_work_summaries_in(
    tx: &Transaction<'_>,
    query: &WorkSummaryQuery,
    snapshot: ReadSnapshot,
) -> Result<WorkSummaryPage, WorkSummaryError> {
    let scope = WorkSummaryScopeKey {
        source_id: query.source_id.clone(),
        session_id: query.session_id.clone(),
        worker_id: query.worker_id.clone(),
        turn_id: query.turn_id.clone(),
    };
    validate_scope(&scope)?;
    let stored = stored_summary(tx, &scope, Some(snapshot))?;
    let Some(stored) = stored else {
        return Ok(unknown_page(snapshot));
    };
    let watermark = nonnegative(stored.watermark)?;
    let Some(summary) = decode_pinned_summary(&scope, snapshot, &stored)? else {
        return Ok(WorkSummaryPage {
            summaries: Vec::new(),
            coverage: unknown_coverage(Some(snapshot)),
            history_watermark: Some(watermark),
            snapshot,
        });
    };
    Ok(WorkSummaryPage {
        coverage: summary.evidence_coverage.clone(),
        summaries: vec![summary],
        history_watermark: Some(watermark),
        snapshot,
    })
}

/// Reads the latest pinned summary no newer than `requested_snapshot` only
/// when the exact scope is provably unchanged through that pin and every
/// admitted fact reference still validates there. The public compact facade
/// deliberately continues to use `query_work_summaries_in` for exact reads.
/// A facade caller must resolve the requested snapshot and enforce its normal
/// authorization and retention checks inside this same read transaction.
pub(crate) fn query_work_summaries_at_or_before_in(
    tx: &Transaction<'_>,
    query: &WorkSummaryQuery,
    requested_snapshot: ReadSnapshot,
) -> Result<WorkSummaryPage, WorkSummaryError> {
    let scope = WorkSummaryScopeKey {
        source_id: query.source_id.clone(),
        session_id: query.session_id.clone(),
        worker_id: query.worker_id.clone(),
        turn_id: query.turn_id.clone(),
    };
    validate_scope(&scope)?;

    let Ok(requested_watermark) = i64::try_from(requested_snapshot.watermark()) else {
        return Ok(unknown_page(requested_snapshot));
    };
    let requested_text = requested_snapshot.to_string();
    let digit_count = requested_text
        .as_bytes()
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let snapshot_prefix = &requested_text[..requested_text.len() - digit_count];
    let candidate = match stored_pinned_summary_at_or_before(
        tx,
        &scope,
        snapshot_prefix,
        requested_watermark,
    ) {
        Ok(row) => row,
        Err(WorkSummaryError::Sqlite(_)) => return Ok(unknown_page(requested_snapshot)),
        Err(error) => return Err(error),
    };
    let Some((snapshot_text, stored)) = candidate else {
        return Ok(unknown_page(requested_snapshot));
    };
    let Ok(summary_snapshot) = snapshot_text.parse::<ReadSnapshot>() else {
        return Ok(unknown_page(requested_snapshot));
    };
    if summary_snapshot.incarnation() != requested_snapshot.incarnation()
        || summary_snapshot.watermark() > requested_snapshot.watermark()
    {
        return Ok(unknown_page(requested_snapshot));
    }

    let validity = scope_validity_in(tx, &scope, summary_snapshot, requested_snapshot)?;
    let ScopeValidity::Unchanged(proof) = validity else {
        return Ok(unknown_page(requested_snapshot));
    };
    let stored_watermark = match nonnegative(stored.watermark) {
        Ok(watermark) => watermark,
        Err(_) => return Ok(unknown_page(requested_snapshot)),
    };
    if stored_watermark > proof.summary_history_watermark {
        return Ok(unknown_page(requested_snapshot));
    }
    let Some(summary) = decode_pinned_summary(&scope, summary_snapshot, &stored)? else {
        return Ok(unknown_page(requested_snapshot));
    };
    if matches!(
        &summary.task,
        SummaryValue::Known(task) | SummaryValue::Partial(task)
            if task.origin == agenturm_kernel::work_summary::TaskOrigin::OperatorTask
    ) {
        return Ok(unknown_page(requested_snapshot));
    }

    match validate_summary_fact_refs_in(
        tx,
        &summary,
        i64::try_from(proof.requested_history_watermark)
            .map_err(|_| WorkSummaryError::Invalid("snapshot watermark"))?,
    ) {
        Ok(()) => {}
        Err(WorkSummaryError::FactReferenceMismatch | WorkSummaryError::ScopeMismatch) => {
            return Ok(unknown_page(requested_snapshot));
        }
        Err(error) => return Err(error),
    }
    debug_assert_eq!(proof.scope, scope);
    debug_assert_eq!(proof.summary_snapshot, summary_snapshot);
    debug_assert_eq!(proof.requested_snapshot, requested_snapshot);

    Ok(WorkSummaryPage {
        coverage: summary.evidence_coverage.clone(),
        summaries: vec![summary],
        history_watermark: Some(stored_watermark),
        snapshot: requested_snapshot,
    })
}

/// Proves whether one exact summary scope stayed unchanged between two global
/// pins. Missing retention metadata, an incomplete v4 locator manifest, an
/// incompatible pin, or an unavailable history query yields `Unknown`.
pub(crate) fn scope_validity_in(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    summary_snapshot: ReadSnapshot,
    requested_snapshot: ReadSnapshot,
) -> Result<ScopeValidity, WorkSummaryError> {
    validate_scope(scope)?;
    if summary_snapshot.incarnation() != requested_snapshot.incarnation()
        || summary_snapshot.watermark() > requested_snapshot.watermark()
    {
        return Ok(ScopeValidity::Unknown);
    }

    let fence = match scope_retention_fence(tx) {
        Ok(Some(fence)) => fence,
        Ok(None) | Err(WorkSummaryError::Sqlite(_)) => return Ok(ScopeValidity::Unknown),
        Err(error) => return Err(error),
    };
    let (Ok(summary_snapshot_watermark), Ok(requested_snapshot_watermark)) = (
        i64::try_from(summary_snapshot.watermark()),
        i64::try_from(requested_snapshot.watermark()),
    ) else {
        return Ok(ScopeValidity::Unknown);
    };
    if fence.snapshot_offset < 0
        || fence.minimum_snapshot_id < fence.snapshot_offset
        || summary_snapshot_watermark < fence.minimum_snapshot_id
        || requested_snapshot_watermark < fence.minimum_snapshot_id
    {
        return Ok(ScopeValidity::Unknown);
    }

    let (Some(summary_history_watermark), Some(requested_history_watermark)) = (
        summary_snapshot_watermark.checked_sub(fence.snapshot_offset),
        requested_snapshot_watermark.checked_sub(fence.snapshot_offset),
    ) else {
        return Ok(ScopeValidity::Unknown);
    };
    if summary_history_watermark < 0 || requested_history_watermark < summary_history_watermark {
        return Ok(ScopeValidity::Unknown);
    }

    let current = match stored_summary(tx, scope, None) {
        Ok(current) => current,
        Err(WorkSummaryError::Sqlite(_)) => return Ok(ScopeValidity::Unknown),
        Err(error) => return Err(error),
    };
    if let Some(current) = current {
        if current.watermark < 0 {
            return Ok(ScopeValidity::Unknown);
        }
        if current.watermark <= requested_history_watermark {
            // Current rows and tombstones have no pinned-snapshot identity.
            // Their watermark alone cannot prove they were already present at
            // the older pin, so do not let one establish unchanged scope.
            return Ok(ScopeValidity::Unknown);
        }
    }

    let has_v4_locators = match table_exists(tx, "agenturm_v4_observation_locators") {
        Ok(exists) => exists,
        Err(_) => return Ok(ScopeValidity::Unknown),
    };
    let changed = if has_v4_locators {
        match v4_locator_manifest_is_complete(tx, scope) {
            Ok(true) => scope_changed_in_v4_locators(
                tx,
                scope,
                summary_history_watermark,
                requested_history_watermark,
            ),
            Ok(false) => return Ok(ScopeValidity::Unknown),
            Err(_) => return Ok(ScopeValidity::Unknown),
        }
    } else {
        scope_changed_in_hot_observations(
            tx,
            scope,
            summary_history_watermark,
            requested_history_watermark,
        )
    };
    match changed {
        Ok(true) => Ok(ScopeValidity::Changed),
        Ok(false) => Ok(ScopeValidity::Unchanged(ScopeValidityProof {
            scope: scope.clone(),
            summary_snapshot,
            requested_snapshot,
            summary_history_watermark: nonnegative(summary_history_watermark)?,
            requested_history_watermark: nonnegative(requested_history_watermark)?,
        })),
        Err(_) => Ok(ScopeValidity::Unknown),
    }
}

struct ScopeRetentionFence {
    snapshot_offset: i64,
    minimum_snapshot_id: i64,
}

fn scope_retention_fence(
    tx: &Transaction<'_>,
) -> Result<Option<ScopeRetentionFence>, WorkSummaryError> {
    Ok(tx
        .query_row(
            "SELECT snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| {
                Ok(ScopeRetentionFence {
                    snapshot_offset: row.get(0)?,
                    minimum_snapshot_id: row.get(1)?,
                })
            },
        )
        .optional()?)
}

fn table_exists(tx: &Transaction<'_>, name: &str) -> Result<bool, WorkSummaryError> {
    Ok(tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1
         )",
        [name],
        |row| row.get(0),
    )?)
}

fn v4_locator_manifest_is_complete(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
) -> Result<bool, WorkSummaryError> {
    if !table_exists(tx, "agenturm_v4_locator_manifest")? {
        return Ok(false);
    }
    let complete = tx
        .query_row(
            "SELECT manifest.locator_count = (
                        SELECT COUNT(*) FROM agenturm_v4_observation_locators AS locator
                        WHERE locator.source_key = source.source_key
                    )
             FROM agenturm_v2_source_keys AS source
             LEFT JOIN agenturm_v4_locator_manifest AS manifest
               ON manifest.source_key = source.source_key
             WHERE source.source_id = ?1",
            [scope.source_id.as_str().as_bytes()],
            |row| row.get::<_, Option<bool>>(0),
        )
        .optional()?
        .flatten()
        .unwrap_or(false);
    Ok(complete)
}

fn scope_changed_in_v4_locators(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    after_sequence: i64,
    through_sequence: i64,
) -> Result<bool, WorkSummaryError> {
    Ok(tx.query_row(
        "SELECT EXISTS(
             SELECT 1
             FROM agenturm_v4_observation_locators AS changed
             JOIN agenturm_v2_source_keys AS source
               ON source.source_key = changed.source_key
             WHERE source.source_id = ?1
               AND changed.history_sequence > ?2
               AND changed.history_sequence <= ?3
               AND (
                    (changed.session_id IS ?4
                        AND (?5 IS NULL OR changed.worker_id IS ?5)
                        AND (?6 IS NULL OR changed.turn_id IS ?6))
                    OR EXISTS (
                        SELECT 1
                        FROM agenturm_v4_observation_locators AS prior
                        WHERE prior.source_key = changed.source_key
                          AND prior.event_id = changed.event_id
                          AND prior.revision < changed.revision
                          AND prior.history_sequence <= ?2
                          AND prior.session_id IS ?4
                          AND (?5 IS NULL OR prior.worker_id IS ?5)
                          AND (?6 IS NULL OR prior.turn_id IS ?6)
                    )
               )
         )",
        params![
            scope.source_id.as_str().as_bytes(),
            after_sequence,
            through_sequence,
            scope.session_id,
            scope.worker_id,
            scope.turn_id
        ],
        |row| row.get(0),
    )?)
}

fn scope_changed_in_hot_observations(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    after_sequence: i64,
    through_sequence: i64,
) -> Result<bool, WorkSummaryError> {
    Ok(tx.query_row(
        "SELECT EXISTS(
             SELECT 1
             FROM agenturm_observations AS changed
             JOIN agenturm_v2_source_keys AS source
               ON source.source_key = changed.source_key
             LEFT JOIN agenturm_v2_session_keys AS changed_session
               ON changed_session.session_key = changed.session_key
              AND changed_session.source_key = changed.source_key
             WHERE source.source_id = ?1
               AND changed.history_sequence > ?2
               AND changed.history_sequence <= ?3
               AND (
                    (changed.scope = 'session'
                        AND changed_session.session_id = ?4
                        AND (?5 IS NULL OR changed.worker_id IS ?5)
                        AND (?6 IS NULL OR changed.turn_id IS ?6))
                    OR EXISTS (
                        SELECT 1
                        FROM agenturm_observations AS prior
                        LEFT JOIN agenturm_v2_session_keys AS prior_session
                          ON prior_session.session_key = prior.session_key
                         AND prior_session.source_key = prior.source_key
                        WHERE prior.source_key = changed.source_key
                          AND prior.event_id = changed.event_id
                          AND prior.revision < changed.revision
                          AND prior.history_sequence <= ?2
                          AND prior.scope = 'session'
                          AND prior_session.session_id = ?4
                          AND (?5 IS NULL OR prior.worker_id IS ?5)
                          AND (?6 IS NULL OR prior.turn_id IS ?6)
                    )
               )
         )",
        params![
            scope.source_id.as_str().as_bytes(),
            after_sequence,
            through_sequence,
            scope.session_id.as_bytes(),
            scope.worker_id,
            scope.turn_id
        ],
        |row| row.get(0),
    )?)
}

fn stored_pinned_summary_at_or_before(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    snapshot_prefix: &str,
    requested_watermark: i64,
) -> Result<Option<(String, StoredSummary)>, WorkSummaryError> {
    let mut statement = tx.prepare(
        "SELECT snapshot_id, history_watermark, summary_json, coverage_json,
                summary_digest, contract_version
         FROM agenturm_work_summaries
         WHERE source_id = ?1 AND session_id = ?2 AND worker_id = ?3
           AND turn_id = ?4 AND snapshot_id <> ''
           AND ((?5 = '' AND instr(snapshot_id, ':') = 0)
                OR (?5 <> '' AND substr(snapshot_id, 1, length(?5)) = ?5))
           AND CAST(substr(snapshot_id, length(?5) + 1) AS INTEGER) <= ?6
         ORDER BY CAST(substr(snapshot_id, length(?5) + 1) AS INTEGER) DESC,
                  snapshot_id DESC
         LIMIT 1",
    )?;
    Ok(statement
        .query_row(
            params![
                scope.source_id.as_str(),
                scope.session_id,
                scope.worker_id.as_deref().unwrap_or(""),
                scope.turn_id.as_deref().unwrap_or(""),
                snapshot_prefix,
                requested_watermark
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    StoredSummary {
                        watermark: row.get(1)?,
                        summary_json: row.get(2)?,
                        coverage_json: row.get(3)?,
                        summary_digest: row.get(4)?,
                        contract_version: row.get(5)?,
                    },
                ))
            },
        )
        .optional()?)
}

fn decode_pinned_summary(
    scope: &WorkSummaryScopeKey,
    snapshot: ReadSnapshot,
    stored: &StoredSummary,
) -> Result<Option<WorkSummary>, WorkSummaryError> {
    let Some(summary_json) = stored.summary_json.as_deref() else {
        return Ok(None);
    };
    let coverage_json =
        stored
            .coverage_json
            .as_deref()
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "active row is missing coverage",
            ))?;
    let summary_digest =
        stored
            .summary_digest
            .as_deref()
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "active row is missing digest",
            ))?;
    let contract_version =
        stored
            .contract_version
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "active row is missing contract version",
            ))?;
    if contract_version != i64::from(WORK_SUMMARY_CONTRACT_VERSION) {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "unsupported contract version",
        ));
    }
    if summary_json.len() > MAX_SUMMARY_BYTES
        || Sha256::digest(summary_json.as_bytes()).as_slice() != summary_digest
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "summary digest or size does not match",
        ));
    }
    let summary: WorkSummary = serde_json::from_str(summary_json)
        .map_err(|_| WorkSummaryError::CorruptStoredSummary("summary JSON is invalid"))?;
    let encoded = encode_summary(&summary)?;
    if encoded.scope != *scope
        || encoded.snapshot_id != Some(snapshot)
        || encoded.watermark != stored.watermark
        || encoded.coverage_json.as_deref() != Some(coverage_json)
        || encoded.summary_digest.as_deref() != Some(summary_digest)
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "stored scope, coverage, watermark or digest disagrees",
        ));
    }
    if summary.evidence_coverage.snapshot_id != Some(snapshot)
        || nonnegative(stored.watermark)? > snapshot.watermark()
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "summary does not fit the requested snapshot",
        ));
    }
    Ok(Some(summary))
}

fn encode_update(update: &WorkSummaryUpdate) -> Result<EncodedSummary, WorkSummaryError> {
    match update {
        WorkSummaryUpdate::Upsert(summary) => encode_summary(summary),
        WorkSummaryUpdate::Remove {
            scope,
            history_watermark,
        } => {
            validate_scope(scope)?;
            Ok(EncodedSummary {
                scope: scope.clone(),
                snapshot_id: None,
                watermark: nonnegative_i64(*history_watermark)?,
                summary_json: None,
                coverage_json: None,
                summary_digest: None,
                contract_version: None,
            })
        }
    }
}

fn encode_summary(summary: &WorkSummary) -> Result<EncodedSummary, WorkSummaryError> {
    if summary.contract_version != WORK_SUMMARY_CONTRACT_VERSION {
        return Err(WorkSummaryError::Invalid("contract version"));
    }
    let scope = scope_from_summary(summary);
    validate_scope(&scope)?;
    let watermark = summary
        .evidence_coverage
        .receipt_sequence
        .ok_or(WorkSummaryError::MissingWatermark)?;
    let watermark = nonnegative_i64(watermark)?;
    if summary.evidence_coverage.snapshot_id != summary.scope.snapshot_id {
        return Err(WorkSummaryError::Invalid("coverage snapshot"));
    }
    if let Some(snapshot) = summary.scope.snapshot_id
        && summary
            .evidence_coverage
            .receipt_sequence
            .is_some_and(|receipt| receipt > snapshot.watermark())
    {
        return Err(WorkSummaryError::Invalid("snapshot watermark"));
    }
    validate_summary_contents(summary, &scope, summary.scope.snapshot_id)?;
    let summary_json = serde_json::to_string(summary)?;
    if summary_json.len() > MAX_SUMMARY_BYTES {
        return Err(WorkSummaryError::Invalid("serialized size"));
    }
    let coverage_json = serde_json::to_string(&summary.evidence_coverage)?;
    let summary_digest = Sha256::digest(summary_json.as_bytes()).to_vec();
    Ok(EncodedSummary {
        scope,
        snapshot_id: summary.scope.snapshot_id,
        watermark,
        summary_json: Some(summary_json),
        coverage_json: Some(coverage_json),
        summary_digest: Some(summary_digest),
        contract_version: Some(i64::from(summary.contract_version)),
    })
}

fn scope_from_summary(summary: &WorkSummary) -> WorkSummaryScopeKey {
    WorkSummaryScopeKey {
        source_id: summary.scope.source_session.source_id.clone(),
        session_id: summary.scope.source_session.session_id.clone(),
        worker_id: summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|turn_worker| turn_worker.worker_id.clone()),
        turn_id: summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|turn_worker| turn_worker.turn_id.clone()),
    }
}

fn validate_summary_contents(
    summary: &WorkSummary,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(), WorkSummaryError> {
    if summary.evidence_refs.len() > agenturm_kernel::work_summary::MAX_WORK_SUMMARY_FACTS {
        return Err(WorkSummaryError::Invalid("evidence reference count"));
    }
    if summary.evidence_coverage.state == agenturm_kernel::work_summary::CoverageState::Complete
        && (summary.evidence_coverage.page_truncated
            || summary.evidence_coverage.collection_truncated
            || !summary.evidence_coverage.reasons.is_empty())
    {
        return Err(WorkSummaryError::Invalid("complete coverage flags"));
    }
    if let SummaryValue::Known(task) | SummaryValue::Partial(task) = &summary.task {
        if let Some(title) = &task.title {
            validate_text(
                title,
                agenturm_kernel::work_summary::MAX_WORK_TASK_TITLE_BYTES,
            )?;
        }
        if let Some(anchor) = task
            .reference
            .as_ref()
            .and_then(|reference| reference.anchor.as_ref())
            && (anchor.source_session.source_id != scope.source_id
                || anchor.source_session.session_id != scope.session_id)
        {
            return Err(WorkSummaryError::ScopeMismatch);
        }
        if let Some(turn_worker) = task
            .reference
            .as_ref()
            .and_then(|reference| reference.anchor.as_ref())
            .and_then(|anchor| anchor.turn_worker.as_ref())
        {
            validate_optional_identifier(turn_worker.worker_id.as_deref())?;
            validate_optional_identifier(turn_worker.turn_id.as_deref())?;
            if scope
                .worker_id
                .as_deref()
                .is_some_and(|worker| turn_worker.worker_id.as_deref() != Some(worker))
                || scope.worker_id.is_none() && turn_worker.worker_id.is_some()
                || scope
                    .turn_id
                    .as_deref()
                    .is_some_and(|turn| turn_worker.turn_id.as_deref() != Some(turn))
                || scope.turn_id.is_none() && turn_worker.turn_id.is_some()
            {
                return Err(WorkSummaryError::ScopeMismatch);
            }
        }
    }
    if let SummaryValue::Known(lifecycle) | SummaryValue::Partial(lifecycle) =
        &summary.source_session.recorded_state
    {
        validate_lifecycle(lifecycle)?;
    }
    if let SummaryValue::Known(relationship) | SummaryValue::Partial(relationship) =
        &summary.source_session.relationship
    {
        validate_identifier(&relationship.parent_session_id, MAX_SESSION_ID_BYTES)?;
    }
    if let SummaryValue::Known(action) | SummaryValue::Partial(action) = &summary.latest_action {
        validate_action(action, scope, snapshot_id)?;
    }
    if let SummaryValue::Known(pending) | SummaryValue::Partial(pending) = &summary.pending_request
    {
        validate_fact(&pending.fact, scope, snapshot_id)?;
    }
    if let SummaryValue::Known(changes) | SummaryValue::Partial(changes) = &summary.reported_changes
    {
        validate_changes(changes, scope, snapshot_id)?;
    }
    if let SummaryValue::Known(verification) | SummaryValue::Partial(verification) =
        &summary.verification
    {
        validate_verification(verification, scope, snapshot_id)?;
    }
    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = &summary.outcome {
        validate_fact(&outcome.fact, scope, snapshot_id)?;
        if let Some(reason_code) = &outcome.reason_code {
            validate_text(
                reason_code,
                agenturm_kernel::work_summary::MAX_WORK_SUMMARY_TEXT_BYTES,
            )?;
        }
    }
    if let SummaryValue::Known(turn_worker) | SummaryValue::Partial(turn_worker) =
        &summary.turn_worker
    {
        validate_optional_identifier(turn_worker.worker_id.as_deref())?;
        validate_optional_identifier(turn_worker.turn_id.as_deref())?;
        if scope
            .worker_id
            .as_deref()
            .is_some_and(|worker| turn_worker.worker_id.as_deref() != Some(worker))
            || scope.worker_id.is_none() && turn_worker.worker_id.is_some()
            || scope
                .turn_id
                .as_deref()
                .is_some_and(|turn| turn_worker.turn_id.as_deref() != Some(turn))
            || scope.turn_id.is_none() && turn_worker.turn_id.is_some()
        {
            return Err(WorkSummaryError::ScopeMismatch);
        }
        if let SummaryValue::Known(fact) | SummaryValue::Partial(fact) =
            &turn_worker.latest_evidence
        {
            validate_fact(fact, scope, snapshot_id)?;
        }
    }
    for fact in &summary.evidence_refs {
        validate_fact(fact, scope, snapshot_id)?;
    }
    Ok(())
}

fn validate_action(
    action: &ActionSummary,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(), WorkSummaryError> {
    validate_text(
        &action.label,
        agenturm_kernel::work_summary::MAX_WORK_SUMMARY_LABEL_BYTES,
    )?;
    validate_fact(&action.fact, scope, snapshot_id)
}

fn validate_changes(
    changes: &ReportedChangesSummary,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(), WorkSummaryError> {
    if changes.records.len() > agenturm_kernel::work_summary::MAX_WORK_SUMMARY_CHANGES {
        return Err(WorkSummaryError::Invalid("reported change count"));
    }
    for record in &changes.records {
        validate_fact(&record.fact, scope, snapshot_id)?;
    }
    Ok(())
}

fn validate_verification(
    verification: &VerificationSummary,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(), WorkSummaryError> {
    if verification.checks.len() > agenturm_kernel::work_summary::MAX_WORK_SUMMARY_CHECKS {
        return Err(WorkSummaryError::Invalid("verification check count"));
    }
    for check in &verification.checks {
        validate_text(
            &check.category,
            agenturm_kernel::work_summary::MAX_WORK_SUMMARY_LABEL_BYTES,
        )?;
        validate_fact(&check.fact, scope, snapshot_id)?;
    }
    Ok(())
}

fn validate_fact(
    fact: &FactRef,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(), WorkSummaryError> {
    if fact.source_id != scope.source_id
        || fact.session_id.as_deref() != Some(scope.session_id.as_str())
        || fact.snapshot_id != snapshot_id
        || fact.worker_id.as_deref() != scope.worker_id.as_deref()
        || fact.turn_id.as_deref() != scope.turn_id.as_deref()
    {
        return Err(WorkSummaryError::ScopeMismatch);
    }
    validate_identifier(&fact.event_id, MAX_EVENT_ID_BYTES)?;
    for value in [
        fact.session_id.as_deref(),
        fact.worker_id.as_deref(),
        fact.turn_id.as_deref(),
        fact.operation_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_identifier(value, MAX_SCOPE_ID_BYTES)?;
    }
    Ok(())
}

/// Validate every fact cited by a summary against the compact admitted
/// observations visible at the caller's already-resolved history watermark.
/// The caller owns `tx`; this helper neither opens nor commits a transaction.
pub(crate) fn validate_summary_fact_refs_in(
    tx: &Transaction<'_>,
    summary: &WorkSummary,
    snapshot_watermark: i64,
) -> Result<(), WorkSummaryError> {
    if snapshot_watermark < 0 {
        return Err(WorkSummaryError::Invalid("snapshot watermark"));
    }

    let scope = scope_from_summary(summary);
    let validate = |fact: &FactRef| {
        validate_fact(fact, &scope, summary.scope.snapshot_id)?;
        validate_admitted_fact_ref_in(tx, fact, snapshot_watermark)
    };

    if let SummaryValue::Known(action) | SummaryValue::Partial(action) = &summary.latest_action {
        validate(&action.fact)?;
    }
    if let SummaryValue::Known(pending) | SummaryValue::Partial(pending) = &summary.pending_request
    {
        validate(&pending.fact)?;
    }
    if let SummaryValue::Known(changes) | SummaryValue::Partial(changes) = &summary.reported_changes
    {
        for record in &changes.records {
            validate(&record.fact)?;
        }
    }
    if let SummaryValue::Known(verification) | SummaryValue::Partial(verification) =
        &summary.verification
    {
        for check in &verification.checks {
            validate(&check.fact)?;
        }
    }
    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = &summary.outcome {
        validate(&outcome.fact)?;
    }
    if let SummaryValue::Known(turn_worker) | SummaryValue::Partial(turn_worker) =
        &summary.turn_worker
        && let SummaryValue::Known(fact) | SummaryValue::Partial(fact) =
            &turn_worker.latest_evidence
    {
        validate(fact)?;
    }
    for fact in &summary.evidence_refs {
        validate(fact)?;
    }
    Ok(())
}

fn validate_admitted_fact_ref_in(
    tx: &Transaction<'_>,
    fact: &FactRef,
    snapshot_watermark: i64,
) -> Result<(), WorkSummaryError> {
    let mut statement = tx.prepare(
        "SELECT h.sequence, o.scope, o.session_key, ss.session_id,
                o.worker_id, o.turn_id, o.operation_id, o.observed_at_unix_ns
         FROM agenturm_observations AS o
         JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE s.source_id = ?1 AND o.event_id = ?2 AND o.revision = ?3",
    )?;
    let rows = statement
        .query_map(
            params![
                fact.source_id.as_str().as_bytes(),
                fact.event_id,
                i64::from(fact.revision)
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, i64>(7)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() != 1 {
        return Err(WorkSummaryError::FactReferenceMismatch);
    }

    let Some((
        history_sequence,
        observation_scope,
        session_key,
        session_id,
        worker_id,
        turn_id,
        operation_id,
        observed_at_unix_ns,
    )) = rows.into_iter().next()
    else {
        return Err(WorkSummaryError::FactReferenceMismatch);
    };
    let session_matches = match (
        observation_scope.as_str(),
        session_key,
        session_id.as_deref(),
    ) {
        ("source", None, None) => fact.session_id.is_none(),
        ("session", Some(_), Some(session_id)) => {
            fact.session_id.as_deref().map(str::as_bytes) == Some(session_id)
        }
        _ => false,
    };
    let observed_at_unix_ns =
        u64::try_from(observed_at_unix_ns).map_err(|_| WorkSummaryError::FactReferenceMismatch)?;
    let observed_at_unix_ns = (observed_at_unix_ns != 0).then_some(observed_at_unix_ns);
    if history_sequence <= 0
        || history_sequence > snapshot_watermark
        || !session_matches
        || fact.worker_id != worker_id
        || fact.turn_id != turn_id
        || fact.operation_id != operation_id
        || fact.observed_at_unix_ns != observed_at_unix_ns
    {
        return Err(WorkSummaryError::FactReferenceMismatch);
    }
    Ok(())
}

fn validate_lifecycle(lifecycle: &RecordedLifecycle) -> Result<(), WorkSummaryError> {
    validate_text(
        &lifecycle.state,
        agenturm_kernel::work_summary::MAX_WORK_SUMMARY_LABEL_BYTES,
    )?;
    if let Some(reason_code) = &lifecycle.reason_code {
        validate_text(
            reason_code,
            agenturm_kernel::work_summary::MAX_WORK_SUMMARY_TEXT_BYTES,
        )?;
    }
    Ok(())
}

fn validate_scope(scope: &WorkSummaryScopeKey) -> Result<(), WorkSummaryError> {
    validate_identifier(scope.source_id.as_str(), MAX_SOURCE_ID_BYTES)?;
    validate_identifier(&scope.session_id, MAX_SESSION_ID_BYTES)?;
    for value in [scope.worker_id.as_deref(), scope.turn_id.as_deref()]
        .into_iter()
        .flatten()
    {
        validate_identifier(value, MAX_SCOPE_ID_BYTES)?;
    }
    Ok(())
}

fn validate_identifier(value: &str, max_bytes: usize) -> Result<(), WorkSummaryError> {
    if value.is_empty() || value.len() > max_bytes || value.contains('\0') {
        return Err(WorkSummaryError::Invalid("identifier"));
    }
    Ok(())
}

fn validate_optional_identifier(value: Option<&str>) -> Result<(), WorkSummaryError> {
    if let Some(value) = value {
        validate_identifier(value, MAX_SCOPE_ID_BYTES)?;
    }
    Ok(())
}

fn validate_text(value: &str, max_bytes: usize) -> Result<(), WorkSummaryError> {
    if value.len() > max_bytes || value.contains('\0') {
        return Err(WorkSummaryError::Invalid("bounded text"));
    }
    Ok(())
}

fn stored_summary(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<Option<StoredSummary>, WorkSummaryError> {
    Ok(tx
        .query_row(
            "SELECT history_watermark, summary_json, coverage_json,
                    summary_digest, contract_version
             FROM agenturm_work_summaries
             WHERE source_id=?1 AND session_id=?2 AND worker_id=?3
               AND turn_id=?4 AND snapshot_id=?5",
            params![
                scope.source_id.as_str(),
                scope.session_id,
                scope.worker_id.as_deref().unwrap_or(""),
                scope.turn_id.as_deref().unwrap_or(""),
                snapshot_id.map_or_else(String::new, |snapshot| snapshot.to_string()),
            ],
            |row| {
                Ok(StoredSummary {
                    watermark: row.get(0)?,
                    summary_json: row.get(1)?,
                    coverage_json: row.get(2)?,
                    summary_digest: row.get(3)?,
                    contract_version: row.get(4)?,
                })
            },
        )
        .optional()?)
}

fn stored_matches(stored: &StoredSummary, update: &EncodedSummary) -> bool {
    stored.watermark == update.watermark
        && stored.summary_json == update.summary_json
        && stored.coverage_json == update.coverage_json
        && stored.summary_digest == update.summary_digest
        && stored.contract_version == update.contract_version
}

fn insert_summary(tx: &Transaction<'_>, update: &EncodedSummary) -> Result<(), WorkSummaryError> {
    tx.execute(
        "INSERT INTO agenturm_work_summaries
            (source_id, session_id, worker_id, turn_id, snapshot_id,
             history_watermark, contract_version, coverage_json, summary_json, summary_digest)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        update_params(update),
    )?;
    Ok(())
}

fn replace_summary(tx: &Transaction<'_>, update: &EncodedSummary) -> Result<(), WorkSummaryError> {
    tx.execute(
        "UPDATE agenturm_work_summaries
         SET history_watermark=?6, contract_version=?7, coverage_json=?8,
             summary_json=?9, summary_digest=?10
         WHERE source_id=?1 AND session_id=?2 AND worker_id=?3
           AND turn_id=?4 AND snapshot_id=?5",
        update_params(update),
    )?;
    Ok(())
}

type EncodedSummaryParams = (
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
);

fn update_params(update: &EncodedSummary) -> EncodedSummaryParams {
    (
        update.scope.source_id.as_str().to_owned(),
        update.scope.session_id.clone(),
        update.scope.worker_id.clone().unwrap_or_default(),
        update.scope.turn_id.clone().unwrap_or_default(),
        update
            .snapshot_id
            .map_or_else(String::new, |snapshot| snapshot.to_string()),
        update.watermark,
        update.contract_version,
        update.coverage_json.clone(),
        update.summary_json.clone(),
        update.summary_digest.clone(),
    )
}

fn unknown_page(snapshot: ReadSnapshot) -> WorkSummaryPage {
    WorkSummaryPage {
        summaries: Vec::new(),
        coverage: unknown_coverage(Some(snapshot)),
        history_watermark: None,
        snapshot,
    }
}

fn unknown_coverage(snapshot_id: Option<ReadSnapshot>) -> EvidenceCoverage {
    EvidenceCoverage {
        state: agenturm_kernel::work_summary::CoverageState::Unknown,
        page_truncated: false,
        collection_truncated: false,
        retained_observations: None,
        receipt_sequence: None,
        snapshot_id,
        reasons: Vec::new(),
    }
}

fn nonnegative(value: i64) -> Result<u64, WorkSummaryError> {
    u64::try_from(value)
        .map_err(|_| WorkSummaryError::CorruptStoredSummary("negative history watermark"))
}

fn nonnegative_i64(value: u64) -> Result<i64, WorkSummaryError> {
    i64::try_from(value).map_err(|_| WorkSummaryError::Invalid("history watermark"))
}

const WORK_SUMMARY_BACKFILL_KEY: &str = "work_summary_backfill_v1";
const WORK_SUMMARY_RECHECK_KEY: &str = "work_summary_recheck_v1";
const MAX_BACKFILL_SCOPES: usize = 1024;
const MAX_RECHECK_SCOPES: usize = 1024;
const MAX_IN_SCOPE_EVIDENCE: usize = 512;
const MAX_PROJECTED_FACTS: usize = 32;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct WorkSummaryBackfillState {
    ready: bool,
    end_sequence: Option<i64>,
    cursor: Option<WorkSummaryBackfillCursor>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct WorkSummaryBackfillCursor {
    session_key: i64,
    source_key: i64,
    worker_id: String,
    turn_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkSummaryBackfillProgress {
    pub projected_scopes: usize,
    pub complete: bool,
    pub end_sequence: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct WorkSummaryRecheckState {
    cursor: Option<WorkSummaryRecheckCursor>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct WorkSummaryRecheckCursor {
    source_id: String,
    session_id: String,
    worker_id: String,
    turn_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkSummaryRecheckProgress {
    pub rechecked_scopes: usize,
    pub complete: bool,
}

struct LoadedObservation {
    observation: Observation,
    history_sequence: i64,
    admitted_at_unix_ns: i64,
}

fn read_retention_cutoff_in(tx: &Transaction<'_>) -> Result<u64, WorkSummaryError> {
    let cutoff: Option<i64> = tx
        .query_row(
            "SELECT cutoff_unix_ns FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .or_else(|error| match error {
            rusqlite::Error::SqliteFailure(_, _) => Ok(None),
            other => Err(other),
        })?;
    let Some(cutoff) = cutoff else {
        return Ok(0);
    };
    u64::try_from(cutoff).map_err(|_| WorkSummaryError::Invalid("retention cutoff"))
}

fn backfill_state_in(
    tx: &Transaction<'_>,
) -> Result<Option<WorkSummaryBackfillState>, WorkSummaryError> {
    let value: Option<String> = tx
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [WORK_SUMMARY_BACKFILL_KEY],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|json| {
            serde_json::from_str(&json)
                .map_err(|_| WorkSummaryError::Invalid("stored work-summary backfill state"))
        })
        .transpose()
}

fn write_backfill_state_in(
    tx: &Transaction<'_>,
    state: &WorkSummaryBackfillState,
) -> Result<(), WorkSummaryError> {
    let value = serde_json::to_string(state)?;
    tx.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![WORK_SUMMARY_BACKFILL_KEY, value],
    )?;
    Ok(())
}

fn recheck_state_in(
    tx: &Transaction<'_>,
) -> Result<Option<WorkSummaryRecheckState>, WorkSummaryError> {
    let value: Option<String> = tx
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [WORK_SUMMARY_RECHECK_KEY],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|json| {
            serde_json::from_str(&json)
                .map_err(|_| WorkSummaryError::Invalid("stored work-summary recheck state"))
        })
        .transpose()
}

fn write_recheck_state_in(
    tx: &Transaction<'_>,
    state: &WorkSummaryRecheckState,
) -> Result<(), WorkSummaryError> {
    let value = serde_json::to_string(state)?;
    tx.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![WORK_SUMMARY_RECHECK_KEY, value],
    )?;
    Ok(())
}

pub(crate) fn initialize_work_summary_state_in(
    tx: &Transaction<'_>,
) -> Result<(), WorkSummaryError> {
    if backfill_state_in(tx)?.is_some() {
        return Ok(());
    }
    let end: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
        [],
        |row| row.get(0),
    )?;
    write_backfill_state_in(
        tx,
        &WorkSummaryBackfillState {
            ready: end == 0,
            end_sequence: (end != 0).then_some(end),
            cursor: None,
        },
    )
}

fn work_summary_schema_present_in(tx: &Transaction<'_>) -> Result<bool, WorkSummaryError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master
                           WHERE type = 'table' AND name = 'agenturm_work_summaries')",
        [],
        |row| row.get(0),
    )?)
}

fn observation_age_time(observation: &Observation, admitted_at_unix_ns: u64) -> u64 {
    match &observation.kind {
        ObservationKind::Activity { category }
            if category == "session_discovered" && observation.observed_at_unix_ns == 0 =>
        {
            admitted_at_unix_ns
        }
        _ => observation.observed_at_unix_ns,
    }
}

struct ObservationRow {
    event_id: String,
    revision: i64,
    session_id: Option<Vec<u8>>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    history_sequence: i64,
    admitted_at_unix_ns: i64,
}

fn decode_observation_row(
    source_id: &str,
    row: ObservationRow,
) -> Result<LoadedObservation, WorkSummaryError> {
    let harness_id =
        ExtensionId::parse(source_id).map_err(|_| WorkSummaryError::Invalid("source ID"))?;
    let session_id = row
        .session_id
        .map(|bytes| String::from_utf8(bytes).map_err(|_| WorkSummaryError::Invalid("session ID")))
        .transpose()?;
    let revision =
        u32::try_from(row.revision).map_err(|_| WorkSummaryError::Invalid("revision"))?;
    let observed_at_unix_ns = u64::try_from(row.observed_at_unix_ns)
        .map_err(|_| WorkSummaryError::Invalid("observed time"))?;
    let kind = crate::v2_kind::decode_kind_fields(row.kind_code, row.state_code, &row.kind_json)
        .map_err(|_| WorkSummaryError::Invalid("observation kind"))?;
    Ok(LoadedObservation {
        observation: Observation {
            harness_id,
            event_id: row.event_id,
            revision,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id,
                worker_id: row.worker_id,
                turn_id: row.turn_id,
                operation_id: row.operation_id,
            },
            observed_at_unix_ns,
            kind,
        },
        history_sequence: row.history_sequence,
        admitted_at_unix_ns: row.admitted_at_unix_ns,
    })
}

fn load_visible_scope_observations_in(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    watermark: i64,
    cutoff: u64,
) -> Result<(Vec<LoadedObservation>, bool, bool), WorkSummaryError> {
    let mut statement = tx.prepare(
        "SELECT o.event_id, o.revision, ss.session_id, o.worker_id, o.turn_id,
                o.operation_id, o.observed_at_unix_ns, o.kind_json, o.kind_code,
                o.state_code, o.history_sequence, h.admitted_at_unix_ns
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE s.source_id = ?1 AND o.scope = 'session'
           AND ss.session_id = ?2
           AND COALESCE(o.worker_id, '') = ?3
           AND COALESCE(o.turn_id, '') = ?4
           AND o.history_sequence <= ?5
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations AS newer
               WHERE newer.source_key = o.source_key
                 AND newer.event_id = o.event_id
                 AND newer.revision > o.revision
                 AND newer.history_sequence <= ?5
           )
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations AS retired
               WHERE retired.source_id = ?6
                 AND retired.event_id = o.event_id
                 AND retired.revision > o.revision
           )
         ORDER BY o.history_sequence DESC, o.event_id DESC, o.revision DESC
         LIMIT ?7",
    )?;
    let fetch_limit = i64::try_from(MAX_IN_SCOPE_EVIDENCE + 1)
        .map_err(|_| WorkSummaryError::Invalid("evidence limit"))?;
    let source_text = scope.source_id.as_str();
    let rows = statement
        .query_map(
            params![
                source_text.as_bytes(),
                scope.session_id.as_bytes(),
                scope.worker_id.as_deref().unwrap_or(""),
                scope.turn_id.as_deref().unwrap_or(""),
                watermark,
                source_text,
                fetch_limit
            ],
            |row| {
                Ok(ObservationRow {
                    event_id: row.get(0)?,
                    revision: row.get(1)?,
                    session_id: row.get(2)?,
                    worker_id: row.get(3)?,
                    turn_id: row.get(4)?,
                    operation_id: row.get(5)?,
                    observed_at_unix_ns: row.get(6)?,
                    kind_json: row.get(7)?,
                    kind_code: row.get(8)?,
                    state_code: row.get(9)?,
                    history_sequence: row.get(10)?,
                    admitted_at_unix_ns: row.get(11)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut observations = Vec::new();
    let mut expired_seen = false;
    let mut truncated = false;
    for row in rows {
        if observations.len() >= MAX_IN_SCOPE_EVIDENCE {
            truncated = true;
            break;
        }
        let loaded = decode_observation_row(source_text, row)?;
        let admitted = u64::try_from(loaded.admitted_at_unix_ns)
            .map_err(|_| WorkSummaryError::Invalid("admitted time"))?;
        if observation_age_time(&loaded.observation, admitted) < cutoff {
            expired_seen = true;
            continue;
        }
        observations.push(loaded);
    }
    Ok((observations, expired_seen, truncated))
}

fn decode_current_summary(
    scope: &WorkSummaryScopeKey,
    stored: &StoredSummary,
) -> Result<Option<WorkSummary>, WorkSummaryError> {
    let Some(summary_json) = stored.summary_json.as_deref() else {
        return Ok(None);
    };
    let coverage_json =
        stored
            .coverage_json
            .as_deref()
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "current row is missing coverage",
            ))?;
    let summary_digest =
        stored
            .summary_digest
            .as_deref()
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "current row is missing digest",
            ))?;
    let contract_version =
        stored
            .contract_version
            .ok_or(WorkSummaryError::CorruptStoredSummary(
                "current row is missing contract version",
            ))?;
    if contract_version != i64::from(WORK_SUMMARY_CONTRACT_VERSION) {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "unsupported contract version",
        ));
    }
    if summary_json.len() > MAX_SUMMARY_BYTES
        || Sha256::digest(summary_json.as_bytes()).as_slice() != summary_digest
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "summary digest or size does not match",
        ));
    }
    let summary: WorkSummary = serde_json::from_str(summary_json)
        .map_err(|_| WorkSummaryError::CorruptStoredSummary("summary JSON is invalid"))?;
    if summary.scope.snapshot_id.is_some() || summary.evidence_coverage.snapshot_id.is_some() {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "current summary unexpectedly names a pinned snapshot",
        ));
    }
    let encoded = encode_summary(&summary)?;
    if encoded.scope != *scope
        || encoded.snapshot_id.is_some()
        || encoded.watermark != stored.watermark
        || encoded.coverage_json.as_deref() != Some(coverage_json)
        || encoded.summary_digest.as_deref() != Some(summary_digest)
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "stored scope, coverage, watermark or digest disagrees",
        ));
    }
    Ok(Some(summary))
}

fn preserved_operator_task(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
) -> Result<Option<SummaryValue<agenturm_kernel::work_summary::WorkTask>>, WorkSummaryError> {
    let Some(stored) = stored_summary(tx, scope, None)? else {
        return Ok(None);
    };
    let Some(summary) = decode_current_summary(scope, &stored)? else {
        return Ok(None);
    };
    match summary.task {
        task @ (SummaryValue::Known(agenturm_kernel::work_summary::WorkTask {
            origin: TaskOrigin::OperatorTask,
            ..
        })
        | SummaryValue::Partial(agenturm_kernel::work_summary::WorkTask {
            origin: TaskOrigin::OperatorTask,
            ..
        })) => Ok(Some(task)),
        _ => Ok(None),
    }
}

fn action_from_observation(
    observation: &Observation,
    snapshot_id: Option<ReadSnapshot>,
) -> ActionSummary {
    let (kind, result, label) = match &observation.kind {
        ObservationKind::SessionStarted => (
            WorkActionKind::Session,
            ActionResult::Started,
            "session started",
        ),
        ObservationKind::SessionEnded => (
            WorkActionKind::Session,
            ActionResult::Completed,
            "session ended",
        ),
        ObservationKind::Lifecycle { state, .. } => (
            WorkActionKind::Lifecycle,
            match state.as_str() {
                "running" => ActionResult::Started,
                "completed" => ActionResult::Completed,
                "failed" => ActionResult::Failed,
                "interrupted" => ActionResult::Interrupted,
                "paused" => ActionResult::Recorded,
                _ => ActionResult::Unknown,
            },
            "lifecycle recorded",
        ),
        ObservationKind::Check { result, .. } => (
            WorkActionKind::Verification,
            match verification_outcome::parse_check_result(result) {
                CheckResult::Passed => ActionResult::Passed,
                CheckResult::Failed => ActionResult::Failed,
                CheckResult::Unknown => ActionResult::Unknown,
            },
            "verification recorded",
        ),
        ObservationKind::FileEdit(_) => (
            WorkActionKind::FileEdit,
            ActionResult::Recorded,
            "reported edit recorded",
        ),
        ObservationKind::FileChange(_) => (
            WorkActionKind::FileChange,
            ActionResult::Recorded,
            "reported change recorded",
        ),
        ObservationKind::Tool {
            category, result, ..
        } => (
            match category.as_str() {
                "shell" => WorkActionKind::Command,
                "file" => WorkActionKind::FileOperation,
                "mcp" => WorkActionKind::Mcp,
                _ => WorkActionKind::Tool,
            },
            operation_lifecycle::parse_operation_result(result),
            "tool operation recorded",
        ),
        ObservationKind::McpCall { result, .. } => (
            WorkActionKind::Mcp,
            operation_lifecycle::parse_operation_result(result),
            "mcp operation recorded",
        ),
        ObservationKind::NativeRequest(_) => (
            WorkActionKind::Permission,
            ActionResult::Recorded,
            "human request recorded",
        ),
        ObservationKind::PermissionDecision(_) => (
            WorkActionKind::Permission,
            ActionResult::Recorded,
            "permission decision recorded",
        ),
        ObservationKind::Relationship { .. }
        | ObservationKind::WorkerSpawn(_)
        | ObservationKind::WorkerLaunch(_) => (
            WorkActionKind::Delegation,
            ActionResult::Recorded,
            "delegation recorded",
        ),
        ObservationKind::Message { role } if role == "user" => (
            WorkActionKind::UserRequest,
            ActionResult::Recorded,
            "user message recorded",
        ),
        ObservationKind::Diagnostic { severity, .. } => (
            WorkActionKind::Diagnostic,
            if severity == "error" {
                ActionResult::Failed
            } else {
                ActionResult::Recorded
            },
            "diagnostic recorded",
        ),
        ObservationKind::PullRequestRaised { .. } => (
            WorkActionKind::PullRequest,
            ActionResult::Completed,
            "pull request recorded",
        ),
        ObservationKind::Usage { .. }
        | ObservationKind::CreditUsage { .. }
        | ObservationKind::ReportedCost(_)
        | ObservationKind::SpanTokenUsage(_)
        | ObservationKind::Activity { .. }
        | ObservationKind::Message { .. }
        | ObservationKind::TraceSpan(_)
        | ObservationKind::TraceProgress(_)
        | ObservationKind::HostSample(_)
        | ObservationKind::MetricPoint(_)
        | ObservationKind::MetricDescriptor(_)
        | ObservationKind::TraceSpanSummary(_)
        | ObservationKind::OtlpActivityLog(_)
        | ObservationKind::OtlpErrorLog(_)
        | ObservationKind::InternalReview(_) => (
            WorkActionKind::Activity,
            ActionResult::Recorded,
            "recorded activity",
        ),
        ObservationKind::ArtifactRevision(_) => (
            WorkActionKind::Activity,
            ActionResult::Recorded,
            "recorded artifact revision",
        ),
    };
    ActionSummary {
        kind,
        result,
        label: label.to_owned(),
        fact: FactRef::from_observation(observation, snapshot_id),
    }
}

fn build_current_summary(
    scope: &WorkSummaryScopeKey,
    observations: &[LoadedObservation],
    watermark: u64,
    expired_seen: bool,
    truncated: bool,
    preserved_task: Option<SummaryValue<agenturm_kernel::work_summary::WorkTask>>,
) -> WorkSummary {
    let kernel_observations: Vec<Observation> = observations
        .iter()
        .map(|loaded| loaded.observation.clone())
        .collect();
    let evidence: Vec<&Observation> = kernel_observations.iter().collect();
    let operation_reduction = operation_lifecycle::reduce_operations(&evidence, None);
    let verification =
        verification_outcome::reduce_verification_outcomes(&evidence, None, truncated);
    let outcome_key = verification_outcome::OutcomeScopeKey {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
    };
    let scoped = verification.scope(&outcome_key);

    let latest_observation = observations
        .iter()
        .max_by(|left, right| {
            (
                left.observation.observed_at_unix_ns,
                left.observation.event_id.as_str(),
                left.observation.revision,
            )
                .cmp(&(
                    right.observation.observed_at_unix_ns,
                    right.observation.event_id.as_str(),
                    right.observation.revision,
                ))
        })
        .map(|loaded| &loaded.observation);

    let latest_lifecycle = observations
        .iter()
        .filter_map(|loaded| match &loaded.observation.kind {
            ObservationKind::Lifecycle { state, reason_code }
                if agenturm_kernel::is_lifecycle_state(state) =>
            {
                Some((loaded, state.clone(), reason_code.clone()))
            }
            _ => None,
        })
        .max_by(|left, right| {
            (
                left.0.observation.observed_at_unix_ns,
                left.0.observation.event_id.as_str(),
                left.0.observation.revision,
            )
                .cmp(&(
                    right.0.observation.observed_at_unix_ns,
                    right.0.observation.event_id.as_str(),
                    right.0.observation.revision,
                ))
        });

    let recorded_lifecycle =
        latest_lifecycle
            .as_ref()
            .map(|(_, state, reason)| RecordedLifecycle {
                state: state.clone(),
                reason_code: reason.clone(),
            });
    let latest_action =
        latest_observation.map(|observation| action_from_observation(observation, None));
    let outcome = if let Some(outcome) = scoped.and_then(|entry| entry.outcome.as_ref()) {
        Some(OutcomeSummary {
            state: outcome.state,
            reason_code: outcome.reason_code.clone(),
            fact: outcome.fact.clone(),
        })
    } else if let Some((loaded, state, reason_code)) = &latest_lifecycle {
        Some(OutcomeSummary {
            state: OutcomeState::from_recorded_state(state),
            reason_code: reason_code.clone(),
            fact: FactRef::from_observation(&loaded.observation, None),
        })
    } else {
        None
    };

    let pending_request = scoped
        .and_then(|entry| {
            entry
                .pending_requests
                .iter()
                .find(|request| request.is_pending())
        })
        .map(|request| PendingRequestSummary {
            kind: Some(request.kind),
            reason: request.reason,
            seen: None,
            fact: request.fact.clone(),
        });

    let reported_changes = if operation_reduction.reported_changes.is_empty() {
        None
    } else {
        let all = operation_reduction.reported_changes;
        let total = all.len();
        let records_take = agenturm_kernel::work_summary::MAX_WORK_SUMMARY_CHANGES.min(total);
        let records = all[total - records_take..].to_vec();
        Some(ReportedChangesSummary {
            records_total: SummaryValue::Known(u64::try_from(total).unwrap_or(u64::MAX)),
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            reported_targets: SummaryValue::Known(
                u64::try_from(
                    records
                        .iter()
                        .filter(|record| {
                            record.evidence
                                == agenturm_kernel::work_summary::ChangeEvidence::ReportedTarget
                        })
                        .count(),
                )
                .unwrap_or(u64::MAX),
            ),
            records,
            records_truncated: total > records_take,
        })
    };

    let verification_summary = scoped.and_then(|entry| {
        if entry.checks.is_empty() && entry.verification_status == VerificationStatus::Unknown {
            None
        } else {
            Some(VerificationSummary {
                status: entry.verification_status,
                checks_total: entry.checks_total.clone(),
                failed_checks: entry.failed_checks.clone(),
                checks: entry.checks.clone(),
                checks_truncated: entry.checks_truncated,
            })
        }
    });

    let relationship = observations
        .iter()
        .filter_map(|loaded| match &loaded.observation.kind {
            ObservationKind::Relationship {
                relationship_kind,
                parent_session_id,
            } => Some(agenturm_kernel::work_summary::RelationshipSummary {
                parent_session_id: parent_session_id.clone(),
                kind: *relationship_kind,
            }),
            _ => None,
        })
        .next_back();

    let mut facts = Vec::new();
    let mut seen_facts = BTreeSet::new();
    for loaded in observations {
        let fact = FactRef::from_observation(&loaded.observation, None);
        let key = (fact.event_id.clone(), fact.revision);
        if seen_facts.insert(key) {
            facts.push(fact);
            if facts.len() == MAX_PROJECTED_FACTS {
                break;
            }
        }
    }

    let coverage_state = if truncated || expired_seen {
        CoverageState::Partial
    } else {
        CoverageState::Complete
    };
    let mut reasons = Vec::new();
    if truncated {
        reasons.push(CoverageReason::CollectionLimitReached);
    }
    if expired_seen {
        reasons.push(CoverageReason::EarlierObservationsOmitted);
    }
    let mut summary = WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: agenturm_kernel::work_summary::WorkSummaryScope {
            source_session: agenturm_kernel::work_summary::SourceSessionKey {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone(),
            },
            turn_worker: (scope.worker_id.is_some() || scope.turn_id.is_some()).then(|| {
                agenturm_kernel::work_summary::TurnWorkerKey {
                    worker_id: scope.worker_id.clone(),
                    turn_id: scope.turn_id.clone(),
                }
            }),
            snapshot_id: None,
        },
        task: preserved_task.unwrap_or(SummaryValue::Unknown),
        source_session: SourceSessionSummary {
            recorded_state: recorded_lifecycle
                .clone()
                .map(SummaryValue::Known)
                .unwrap_or(SummaryValue::Unknown),
            relationship: relationship
                .map(SummaryValue::Known)
                .unwrap_or(SummaryValue::Unknown),
            updated_at_unix_ns: observations
                .iter()
                .map(|loaded| loaded.observation.observed_at_unix_ns)
                .filter(|time| *time != 0)
                .max(),
        },
        turn_worker: if scope.worker_id.is_some() || scope.turn_id.is_some() {
            SummaryValue::Known(TurnWorkerSummary {
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
                recorded_turns: scope
                    .turn_id
                    .as_ref()
                    .map(|_| SummaryValue::Known(1))
                    .unwrap_or(SummaryValue::Unknown),
                state: recorded_lifecycle
                    .map(SummaryValue::Known)
                    .unwrap_or(SummaryValue::Unknown),
                latest_evidence: latest_action
                    .as_ref()
                    .map(|action| SummaryValue::Known(action.fact.clone()))
                    .unwrap_or(SummaryValue::Unknown),
            })
        } else {
            SummaryValue::Unknown
        },
        latest_action: latest_action
            .map(SummaryValue::Known)
            .unwrap_or(SummaryValue::Unknown),
        pending_request: pending_request
            .map(SummaryValue::Known)
            .unwrap_or(SummaryValue::Unknown),
        reported_changes: reported_changes
            .map(SummaryValue::Known)
            .unwrap_or(SummaryValue::Unknown),
        verification: verification_summary
            .map(SummaryValue::Known)
            .unwrap_or(SummaryValue::Unknown),
        outcome: outcome
            .map(SummaryValue::Known)
            .unwrap_or(SummaryValue::Unknown),
        usage: SummaryValue::Unknown,
        evidence_refs: facts,
        evidence_coverage: EvidenceCoverage {
            state: if observations.is_empty() {
                CoverageState::Unknown
            } else {
                coverage_state
            },
            page_truncated: truncated,
            collection_truncated: truncated,
            retained_observations: u64::try_from(observations.len()).ok(),
            receipt_sequence: Some(watermark),
            snapshot_id: None,
            reasons,
        },
    };
    if observations.is_empty() {
        // Keep only preserved human-authored task material when no surviving evidence exists.
        summary.source_session = SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Unknown,
            updated_at_unix_ns: None,
        };
        summary.turn_worker = SummaryValue::Unknown;
        summary.latest_action = SummaryValue::Unknown;
        summary.pending_request = SummaryValue::Unknown;
        summary.reported_changes = SummaryValue::Unknown;
        summary.verification = SummaryValue::Unknown;
        summary.outcome = SummaryValue::Unknown;
        summary.evidence_refs.clear();
    }
    summary
}

fn refresh_scope_in(
    tx: &Transaction<'_>,
    scope: &WorkSummaryScopeKey,
    watermark: i64,
    cutoff: u64,
) -> Result<bool, WorkSummaryError> {
    if watermark < 0 {
        return Err(WorkSummaryError::Invalid("history watermark"));
    }
    let existing = stored_summary(tx, scope, None)?;
    if let Some(stored) = &existing
        && stored.watermark > watermark
    {
        return Ok(false);
    }
    // Decode existing current content before replacing so corrupt state is
    // surfaced and human task preservation is never silently discarded.
    let preserved_task = preserved_operator_task(tx, scope)?;
    let (observations, expired_seen, truncated) =
        load_visible_scope_observations_in(tx, scope, watermark, cutoff)?;
    let watermark_u64 =
        u64::try_from(watermark).map_err(|_| WorkSummaryError::Invalid("history watermark"))?;
    if observations.is_empty() && preserved_task.is_none() {
        match apply_summary_update_in(
            tx,
            &WorkSummaryUpdate::Remove {
                scope: scope.clone(),
                history_watermark: watermark_u64,
            },
        ) {
            Ok(()) => return Ok(true),
            Err(WorkSummaryError::WatermarkConflict { .. }) => {}
            Err(WorkSummaryError::StaleWatermark { .. }) => return Ok(false),
            Err(error) => return Err(error),
        }
        if let Some(stored) = &existing {
            if stored.watermark != watermark {
                return Err(WorkSummaryError::CorruptStoredSummary(
                    "unexpected watermark during recheck",
                ));
            }
            tx.execute(
                "DELETE FROM agenturm_work_summaries
                 WHERE source_id=?1 AND session_id=?2 AND worker_id=?3
                   AND turn_id=?4 AND snapshot_id=''",
                params![
                    scope.source_id.as_str(),
                    scope.session_id,
                    scope.worker_id.as_deref().unwrap_or(""),
                    scope.turn_id.as_deref().unwrap_or("")
                ],
            )?;
            apply_summary_update_in(
                tx,
                &WorkSummaryUpdate::Remove {
                    scope: scope.clone(),
                    history_watermark: watermark_u64,
                },
            )?;
        }
        return Ok(true);
    }
    let summary = build_current_summary(
        scope,
        &observations,
        watermark_u64,
        expired_seen,
        truncated,
        preserved_task,
    );
    match apply_summary_update_in(tx, &WorkSummaryUpdate::Upsert(summary.clone())) {
        Ok(()) => Ok(true),
        Err(WorkSummaryError::WatermarkConflict { .. }) => {
            // Retention cutoff and redaction can invalidate facts without a new
            // history sequence. Rewriting the same watermark inside this write
            // transaction is the explicit retention recheck path.
            let encoded = encode_summary(&summary)?;
            if let Some(stored) = &existing
                && stored.watermark != encoded.watermark
            {
                return Err(WorkSummaryError::CorruptStoredSummary(
                    "conflicting watermark is not the existing current watermark",
                ));
            }
            replace_summary(tx, &encoded)?;
            Ok(true)
        }
        Err(WorkSummaryError::StaleWatermark { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn refresh_work_summaries_for_events_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_ids: &[String],
    history_watermark: i64,
) -> Result<(), WorkSummaryError> {
    if !work_summary_schema_present_in(tx)? || event_ids.is_empty() {
        return Ok(());
    }
    let source_id =
        ExtensionId::parse(source_id).map_err(|_| WorkSummaryError::Invalid("source ID"))?;
    let cutoff = read_retention_cutoff_in(tx)?;
    let mut scopes = BTreeSet::new();
    for event_id in event_ids {
        let mut statement = tx.prepare(
            "SELECT ss.session_id, COALESCE(o.worker_id, ''), COALESCE(o.turn_id, '')
             FROM agenturm_observations AS o
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             WHERE s.source_id = ?1 AND o.event_id = ?2 AND o.scope = 'session'",
        )?;
        let rows = statement
            .query_map(params![source_id.as_str().as_bytes(), event_id], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (session_id, worker_id, turn_id) in rows {
            let session_id = String::from_utf8(session_id)
                .map_err(|_| WorkSummaryError::Invalid("session ID"))?;
            scopes.insert((
                session_id,
                (!worker_id.is_empty()).then_some(worker_id),
                (!turn_id.is_empty()).then_some(turn_id),
            ));
        }
    }
    for (session_id, worker_id, turn_id) in scopes {
        let scope = WorkSummaryScopeKey {
            source_id: source_id.clone(),
            session_id,
            worker_id,
            turn_id,
        };
        if validate_scope(&scope).is_ok() {
            refresh_scope_in(tx, &scope, history_watermark, cutoff)?;
        }
    }
    Ok(())
}

pub(crate) fn recheck_work_summaries_in(
    tx: &Transaction<'_>,
    history_watermark: i64,
    scope_budget: usize,
) -> Result<WorkSummaryRecheckProgress, WorkSummaryError> {
    if !(1..=MAX_RECHECK_SCOPES).contains(&scope_budget) {
        return Err(WorkSummaryError::Invalid("recheck scope budget"));
    }
    if !work_summary_schema_present_in(tx)? {
        return Ok(WorkSummaryRecheckProgress {
            rechecked_scopes: 0,
            complete: true,
        });
    }
    let cutoff = read_retention_cutoff_in(tx)?;
    let mut state = recheck_state_in(tx)?.unwrap_or(WorkSummaryRecheckState { cursor: None });
    let cursor = state.cursor.as_ref();
    let fetch_limit = i64::try_from(scope_budget + 1)
        .map_err(|_| WorkSummaryError::Invalid("recheck scope budget"))?;
    let rows = {
        let mut statement = tx.prepare(
            "SELECT source_id, session_id, worker_id, turn_id
             FROM agenturm_work_summaries
             WHERE snapshot_id = ''
               AND summary_json IS NOT NULL
               AND (?1 IS NULL OR
                    source_id > ?1 OR
                    (source_id = ?1 AND
                     (session_id > ?2 OR
                      (session_id = ?2 AND
                       (worker_id > ?3 OR
                        (worker_id = ?3 AND turn_id > ?4))))))
             ORDER BY source_id, session_id, worker_id, turn_id
             LIMIT ?5",
        )?;
        statement
            .query_map(
                params![
                    cursor.map(|cursor| cursor.source_id.as_str()),
                    cursor.map(|cursor| cursor.session_id.as_str()),
                    cursor.map(|cursor| cursor.worker_id.as_str()),
                    cursor.map(|cursor| cursor.turn_id.as_str()),
                    fetch_limit
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let has_more = rows.len() > scope_budget;
    let page = &rows[..rows.len().min(scope_budget)];
    let mut last_cursor = None;
    for (source_text, session_id, worker_id, turn_id) in page {
        last_cursor = Some(WorkSummaryRecheckCursor {
            source_id: source_text.clone(),
            session_id: session_id.clone(),
            worker_id: worker_id.clone(),
            turn_id: turn_id.clone(),
        });
        let Ok(source_id) = ExtensionId::parse(source_text) else {
            continue;
        };
        let scope = WorkSummaryScopeKey {
            source_id,
            session_id: session_id.clone(),
            worker_id: (!worker_id.is_empty()).then(|| worker_id.clone()),
            turn_id: (!turn_id.is_empty()).then(|| turn_id.clone()),
        };
        if validate_scope(&scope).is_ok() {
            refresh_scope_in(tx, &scope, history_watermark, cutoff)?;
        }
    }
    if has_more && last_cursor.is_some() {
        state.cursor = last_cursor;
    } else {
        state.cursor = None;
    }
    write_recheck_state_in(tx, &state)?;
    Ok(WorkSummaryRecheckProgress {
        rechecked_scopes: page.len(),
        complete: state.cursor.is_none(),
    })
}

pub(crate) fn backfill_work_summaries_in(
    tx: &Transaction<'_>,
    scope_budget: usize,
) -> Result<WorkSummaryBackfillProgress, WorkSummaryError> {
    if !(1..=MAX_BACKFILL_SCOPES).contains(&scope_budget) {
        return Err(WorkSummaryError::Invalid("backfill scope budget"));
    }
    let cutoff = read_retention_cutoff_in(tx)?;
    let mut state = match backfill_state_in(tx)? {
        Some(state) => state,
        None => {
            let end: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
                [],
                |row| row.get(0),
            )?;
            WorkSummaryBackfillState {
                ready: false,
                end_sequence: Some(end),
                cursor: None,
            }
        }
    };
    if state.ready {
        return Ok(WorkSummaryBackfillProgress {
            projected_scopes: 0,
            complete: true,
            end_sequence: state.end_sequence.and_then(|end| u64::try_from(end).ok()),
        });
    }
    if state.end_sequence.is_none() {
        state.end_sequence = Some(tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
            [],
            |row| row.get(0),
        )?);
    }
    let end = state.end_sequence.unwrap_or(0);
    let cursor = state.cursor.clone();
    let fetch_limit = i64::try_from(scope_budget + 1)
        .map_err(|_| WorkSummaryError::Invalid("backfill scope budget"))?;
    let mut statement = tx.prepare(
        "SELECT o.session_key, o.source_key, COALESCE(o.worker_id, ''),
                COALESCE(o.turn_id, ''), ss.session_id, s.source_id
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.scope = 'session' AND o.history_sequence <= ?1
           AND (?2 IS NULL OR
                o.session_key > ?2 OR
                (o.session_key = ?2 AND
                 (o.source_key > ?3 OR
                  (o.source_key = ?3 AND
                   (COALESCE(o.worker_id, '') > ?4 OR
                    (COALESCE(o.worker_id, '') = ?4 AND
                     COALESCE(o.turn_id, '') > ?5))))))
         GROUP BY o.session_key, o.source_key, COALESCE(o.worker_id, ''),
                  COALESCE(o.turn_id, '')
         ORDER BY o.session_key, o.source_key, COALESCE(o.worker_id, ''),
                  COALESCE(o.turn_id, '')
         LIMIT ?6",
    )?;
    let rows = statement
        .query_map(
            params![
                end,
                cursor.as_ref().map(|cursor| cursor.session_key),
                cursor.as_ref().map(|cursor| cursor.source_key).unwrap_or(0),
                cursor
                    .as_ref()
                    .map(|cursor| cursor.worker_id.as_str())
                    .unwrap_or(""),
                cursor
                    .as_ref()
                    .map(|cursor| cursor.turn_id.as_str())
                    .unwrap_or(""),
                fetch_limit
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, Vec<u8>>(5)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = rows.len() > scope_budget;
    let page = &rows[..rows.len().min(scope_budget)];
    let mut projected = 0usize;
    let mut last_cursor = None;
    for (session_key, source_key, worker_id, turn_id, session_bytes, source_bytes) in page {
        let session_id = String::from_utf8(session_bytes.clone())
            .map_err(|_| WorkSummaryError::Invalid("session ID"))?;
        let source_text = String::from_utf8(source_bytes.clone())
            .map_err(|_| WorkSummaryError::Invalid("source ID"))?;
        let source_id =
            ExtensionId::parse(&source_text).map_err(|_| WorkSummaryError::Invalid("source ID"))?;
        let scope = WorkSummaryScopeKey {
            source_id,
            session_id,
            worker_id: (!worker_id.is_empty()).then(|| worker_id.clone()),
            turn_id: (!turn_id.is_empty()).then(|| turn_id.clone()),
        };
        if validate_scope(&scope).is_ok() && refresh_scope_in(tx, &scope, end, cutoff)? {
            projected += 1;
        }
        last_cursor = Some(WorkSummaryBackfillCursor {
            session_key: *session_key,
            source_key: *source_key,
            worker_id: worker_id.clone(),
            turn_id: turn_id.clone(),
        });
    }
    if has_more && last_cursor.is_some() {
        state.cursor = last_cursor;
        state.ready = false;
    } else {
        state.cursor = None;
        state.ready = true;
    }
    write_backfill_state_in(tx, &state)?;
    Ok(WorkSummaryBackfillProgress {
        projected_scopes: projected,
        complete: state.ready,
        end_sequence: Some(
            u64::try_from(end).map_err(|_| WorkSummaryError::Invalid("end sequence"))?,
        ),
    })
}

pub(crate) fn query_current_work_summaries_in(
    tx: &Transaction<'_>,
    query: &WorkSummaryQuery,
    snapshot: ReadSnapshot,
    history_watermark: i64,
) -> Result<WorkSummaryPage, WorkSummaryError> {
    if !work_summary_schema_present_in(tx)? {
        return Ok(unknown_page(snapshot));
    }
    let state = backfill_state_in(tx)?;
    if !state.is_some_and(|state| state.ready) {
        return Ok(unknown_page(snapshot));
    }
    let scope = WorkSummaryScopeKey {
        source_id: query.source_id.clone(),
        session_id: query.session_id.clone(),
        worker_id: query.worker_id.clone(),
        turn_id: query.turn_id.clone(),
    };
    validate_scope(&scope)?;
    let Some(stored) = stored_summary(tx, &scope, None)? else {
        return Ok(unknown_page(snapshot));
    };
    let watermark = nonnegative(stored.watermark)?;
    let Some(summary) = decode_current_summary(&scope, &stored)? else {
        return Ok(WorkSummaryPage {
            summaries: Vec::new(),
            coverage: unknown_coverage(Some(snapshot)),
            history_watermark: Some(watermark),
            snapshot,
        });
    };
    if !summary_fact_refs_survive_in(tx, &summary, history_watermark)? {
        return Ok(unknown_page(snapshot));
    }
    Ok(WorkSummaryPage {
        coverage: summary.evidence_coverage.clone(),
        summaries: vec![summary],
        history_watermark: Some(watermark),
        snapshot,
    })
}

fn summary_facts(summary: &WorkSummary) -> Vec<&FactRef> {
    let mut facts = Vec::new();
    if let SummaryValue::Known(action) | SummaryValue::Partial(action) = &summary.latest_action {
        facts.push(&action.fact);
    }
    if let SummaryValue::Known(pending) | SummaryValue::Partial(pending) = &summary.pending_request
    {
        facts.push(&pending.fact);
    }
    if let SummaryValue::Known(changes) | SummaryValue::Partial(changes) = &summary.reported_changes
    {
        facts.extend(changes.records.iter().map(|record| &record.fact));
    }
    if let SummaryValue::Known(verification) | SummaryValue::Partial(verification) =
        &summary.verification
    {
        facts.extend(verification.checks.iter().map(|check| &check.fact));
    }
    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = &summary.outcome {
        facts.push(&outcome.fact);
    }
    if let SummaryValue::Known(turn_worker) | SummaryValue::Partial(turn_worker) =
        &summary.turn_worker
        && let SummaryValue::Known(fact) | SummaryValue::Partial(fact) =
            &turn_worker.latest_evidence
    {
        facts.push(fact);
    }
    facts.extend(summary.evidence_refs.iter());
    facts
}

struct SurvivingFactRow {
    history_sequence: i64,
    observed_at_unix_ns: i64,
    revision: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    admitted_at_unix_ns: i64,
}

fn summary_fact_refs_survive_in(
    tx: &Transaction<'_>,
    summary: &WorkSummary,
    history_watermark: i64,
) -> Result<bool, WorkSummaryError> {
    let cutoff = read_retention_cutoff_in(tx)?;
    for fact in summary_facts(summary) {
        let row: Option<SurvivingFactRow> = tx
            .query_row(
                "SELECT o.history_sequence, o.observed_at_unix_ns, o.revision,
                        o.kind_json, o.kind_code, o.state_code, h.admitted_at_unix_ns
                 FROM agenturm_observations AS o
                 JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                 JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
                 WHERE s.source_id = ?1 AND o.event_id = ?2 AND o.revision = ?3
                   AND o.scope = 'session'",
                params![
                    fact.source_id.as_str().as_bytes(),
                    fact.event_id,
                    i64::from(fact.revision)
                ],
                |row| {
                    Ok(SurvivingFactRow {
                        history_sequence: row.get(0)?,
                        observed_at_unix_ns: row.get(1)?,
                        revision: row.get(2)?,
                        kind_json: row.get(3)?,
                        kind_code: row.get(4)?,
                        state_code: row.get(5)?,
                        admitted_at_unix_ns: row.get(6)?,
                    })
                },
            )
            .optional()?;
        let Some(row) = row else {
            return Ok(false);
        };
        if row.history_sequence <= 0 || row.history_sequence > history_watermark {
            return Ok(false);
        }
        let observed_at = u64::try_from(row.observed_at_unix_ns)
            .map_err(|_| WorkSummaryError::Invalid("observed time"))?;
        let admitted_at = u64::try_from(row.admitted_at_unix_ns)
            .map_err(|_| WorkSummaryError::Invalid("admitted time"))?;
        let kind =
            crate::v2_kind::decode_kind_fields(row.kind_code, row.state_code, &row.kind_json)
                .map_err(|_| WorkSummaryError::Invalid("observation kind"))?;
        let age_time = match &kind {
            ObservationKind::Activity { category }
                if category == "session_discovered" && observed_at == 0 =>
            {
                admitted_at
            }
            _ => observed_at,
        };
        if age_time < cutoff {
            return Ok(false);
        }
        let newer_visible: bool = tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_observations AS newer
                 JOIN agenturm_v2_source_keys AS s ON s.source_key = newer.source_key
                 WHERE s.source_id = ?1 AND newer.event_id = ?2
                   AND newer.revision > ?3 AND newer.history_sequence <= ?4
             )",
            params![
                fact.source_id.as_str().as_bytes(),
                fact.event_id,
                row.revision,
                history_watermark
            ],
            |row| row.get(0),
        )?;
        if newer_visible {
            return Ok(false);
        }
        let newer_retired: bool = tx
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM agenturm_retired_observations
                     WHERE source_id = ?1 AND event_id = ?2 AND revision > ?3
                 )",
                params![fact.source_id.as_str(), fact.event_id, row.revision],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if newer_retired {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn pinned_work_summary_survives_in(
    tx: &Transaction<'_>,
    summary: &WorkSummary,
    history_watermark: i64,
) -> Result<bool, WorkSummaryError> {
    summary_fact_refs_survive_in(tx, summary, history_watermark)
}

pub(crate) fn work_summary_backfill_ready_in(
    tx: &Transaction<'_>,
) -> Result<bool, WorkSummaryError> {
    if !work_summary_schema_present_in(tx)? {
        return Ok(false);
    }
    Ok(backfill_state_in(tx)?.is_some_and(|state| state.ready))
}

pub(crate) fn unknown_work_summary_page(snapshot: ReadSnapshot) -> WorkSummaryPage {
    unknown_page(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::work_summary::{
        CoverageState, EvidenceCoverage, SourceSessionKey, SourceSessionSummary, TurnWorkerKey,
        WorkSummaryScope,
    };
    use rusqlite::Connection;

    const SOURCE_ID: &str = "summary.test";
    const SESSION_ID: &str = "session-1";
    const WORKER_ID: &str = "worker-1";
    const TURN_ID: &str = "turn-1";
    const OPERATION_ID: &str = "operation-1";

    fn fact_ref() -> FactRef {
        FactRef {
            source_id: ExtensionId::parse(SOURCE_ID).expect("valid source ID"),
            session_id: Some(SESSION_ID.to_owned()),
            worker_id: Some(WORKER_ID.to_owned()),
            turn_id: Some(TURN_ID.to_owned()),
            operation_id: Some(OPERATION_ID.to_owned()),
            event_id: "event-1".to_owned(),
            revision: 2,
            observed_at_unix_ns: Some(42),
            snapshot_id: None,
        }
    }

    fn fact_ref_for(
        event_id: &str,
        revision: u32,
        operation_id: &str,
        observed_at: u64,
    ) -> FactRef {
        let mut fact = fact_ref();
        fact.event_id = event_id.to_owned();
        fact.revision = revision;
        fact.operation_id = Some(operation_id.to_owned());
        fact.observed_at_unix_ns = Some(observed_at);
        fact
    }

    fn summary(evidence_refs: Vec<FactRef>) -> WorkSummary {
        let retained_observations = u64::try_from(evidence_refs.len()).ok();
        WorkSummary {
            contract_version: WORK_SUMMARY_CONTRACT_VERSION,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: ExtensionId::parse(SOURCE_ID).expect("valid source ID"),
                    session_id: SESSION_ID.to_owned(),
                },
                turn_worker: Some(TurnWorkerKey {
                    worker_id: Some(WORKER_ID.to_owned()),
                    turn_id: Some(TURN_ID.to_owned()),
                }),
                snapshot_id: None,
            },
            task: SummaryValue::Unknown,
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Unknown,
                updated_at_unix_ns: None,
            },
            turn_worker: SummaryValue::Unknown,
            latest_action: SummaryValue::Unknown,
            pending_request: SummaryValue::Unknown,
            reported_changes: SummaryValue::Unknown,
            verification: SummaryValue::Unknown,
            outcome: SummaryValue::Unknown,
            usage: SummaryValue::Unknown,
            evidence_coverage: EvidenceCoverage {
                state: CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                retained_observations,
                receipt_sequence: Some(8),
                snapshot_id: None,
                reasons: Vec::new(),
            },
            evidence_refs,
        }
    }

    fn pin_summary(mut summary: WorkSummary, snapshot: ReadSnapshot) -> WorkSummary {
        summary.scope.snapshot_id = Some(snapshot);
        summary.evidence_coverage.snapshot_id = Some(snapshot);
        for fact in &mut summary.evidence_refs {
            fact.snapshot_id = Some(snapshot);
        }
        summary
    }

    fn compact_fixture() -> Connection {
        let mut connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(SCHEMA_FRAGMENT)
            .expect("install work-summary fragment");
        connection
            .execute_batch(
                "CREATE TABLE agenturm_v2_source_keys (
                    source_key INTEGER PRIMARY KEY NOT NULL,
                    source_id BLOB NOT NULL UNIQUE
                );
                CREATE TABLE agenturm_v2_session_keys (
                    session_key INTEGER PRIMARY KEY NOT NULL,
                    source_key INTEGER NOT NULL,
                    session_id BLOB NOT NULL,
                    UNIQUE (source_key, session_id)
                );
                CREATE TABLE agenturm_history_batches (
                    sequence INTEGER PRIMARY KEY NOT NULL
                );
                CREATE TABLE agenturm_observations (
                    source_key INTEGER NOT NULL,
                    event_id TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    history_sequence INTEGER NOT NULL,
                    scope TEXT NOT NULL,
                    session_key INTEGER,
                    worker_id TEXT,
                    turn_id TEXT,
                    operation_id TEXT,
                    observed_at_unix_ns INTEGER NOT NULL
                );
                CREATE TABLE agenturm_retention_state (
                    singleton INTEGER PRIMARY KEY,
                    snapshot_offset INTEGER NOT NULL,
                    minimum_snapshot_id INTEGER NOT NULL
                )",
            )
            .expect("create compact observation fixture");
        let tx = connection.transaction().expect("begin fixture transaction");
        tx.execute(
            "INSERT INTO agenturm_v2_source_keys (source_key, source_id) VALUES (1, ?1)",
            [SOURCE_ID.as_bytes()],
        )
        .expect("insert compact source key");
        tx.execute(
            "INSERT INTO agenturm_v2_session_keys (session_key, source_key, session_id)
             VALUES (1, 1, ?1)",
            [SESSION_ID.as_bytes()],
        )
        .expect("insert compact session key");
        tx.execute(
            "INSERT INTO agenturm_history_batches (sequence) VALUES (8)",
            [],
        )
        .expect("insert fixture history batch");
        tx.execute(
            "INSERT INTO agenturm_history_batches (sequence) VALUES (9)",
            [],
        )
        .expect("insert later empty history batch");
        tx.execute(
            "INSERT INTO agenturm_retention_state
                (singleton, snapshot_offset, minimum_snapshot_id)
             VALUES (1, 0, 0)",
            [],
        )
        .expect("insert retention fence");
        tx.execute(
            "INSERT INTO agenturm_observations
                (source_key, event_id, revision, history_sequence, scope, session_key,
                 worker_id, turn_id, operation_id, observed_at_unix_ns)
             VALUES (1, 'event-1', 2, 8, 'session', 1, ?1, ?2, ?3, 42)",
            params![WORKER_ID, TURN_ID, OPERATION_ID],
        )
        .expect("insert admitted observation");
        tx.commit().expect("commit fixture");
        connection
    }

    struct ObservationFixture<'a> {
        event_id: &'a str,
        revision: u32,
        sequence: i64,
        worker_id: &'a str,
        turn_id: &'a str,
        operation_id: &'a str,
        observed_at: i64,
    }

    fn insert_observation(tx: &Transaction<'_>, observation: ObservationFixture<'_>) {
        tx.execute(
            "INSERT INTO agenturm_observations
                (source_key, event_id, revision, history_sequence, scope, session_key,
                 worker_id, turn_id, operation_id, observed_at_unix_ns)
             VALUES (1, ?1, ?2, ?3, 'session', 1, ?4, ?5, ?6, ?7)",
            params![
                observation.event_id,
                i64::from(observation.revision),
                observation.sequence,
                observation.worker_id,
                observation.turn_id,
                observation.operation_id,
                observation.observed_at
            ],
        )
        .expect("insert compact observation");
    }

    fn store_pinned_summary(connection: &mut Connection, summary: WorkSummary) {
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin pinned summary write");
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(summary))
            .expect("store pinned summary");
        tx.commit().expect("commit pinned summary");
    }

    fn query_at_or_before_scope(
        connection: &mut Connection,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        requested_snapshot: ReadSnapshot,
    ) -> WorkSummaryPage {
        let tx = connection
            .transaction()
            .expect("begin per-scope summary read fence");
        let page = query_work_summaries_at_or_before_in(
            &tx,
            &WorkSummaryQuery {
                source_id: ExtensionId::parse(SOURCE_ID).expect("valid source ID"),
                session_id: SESSION_ID.to_owned(),
                worker_id: worker_id.map(str::to_owned),
                turn_id: turn_id.map(str::to_owned),
            },
            requested_snapshot,
        )
        .expect("query per-scope pinned summary");
        tx.commit().expect("finish per-scope summary read fence");
        page
    }

    fn query_at_or_before(
        connection: &mut Connection,
        requested_snapshot: ReadSnapshot,
    ) -> WorkSummaryPage {
        query_at_or_before_scope(
            connection,
            Some(WORKER_ID),
            Some(TURN_ID),
            requested_snapshot,
        )
    }

    fn broad_pinned_summary(
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        snapshot: ReadSnapshot,
    ) -> WorkSummary {
        let mut summary = summary(Vec::new());
        summary.scope.turn_worker =
            (worker_id.is_some() || turn_id.is_some()).then(|| TurnWorkerKey {
                worker_id: worker_id.map(str::to_owned),
                turn_id: turn_id.map(str::to_owned),
            });
        pin_summary(summary, snapshot)
    }

    fn install_v4_locator_probe_schema(connection: &Connection) {
        connection
            .execute_batch(
                "CREATE TABLE agenturm_v4_observation_locators (
                    source_key INTEGER NOT NULL,
                    session_id TEXT,
                    event_id TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    history_sequence INTEGER NOT NULL,
                    worker_id TEXT,
                    turn_id TEXT
                );
                CREATE TABLE agenturm_v4_locator_manifest (
                    source_key INTEGER PRIMARY KEY,
                    locator_count INTEGER NOT NULL
                );
                INSERT INTO agenturm_v4_observation_locators
                    (source_key, session_id, event_id, revision, history_sequence,
                     worker_id, turn_id)
                VALUES (1, 'session-1', 'event-1', 2, 8, 'worker-1', 'turn-1');
                INSERT INTO agenturm_v4_locator_manifest(source_key, locator_count)
                VALUES (1, 1);",
            )
            .expect("install v4 locator proof fixture");
    }

    fn assert_rejected(tx: &Transaction<'_>, summary: &WorkSummary, watermark: i64) {
        assert!(matches!(
            validate_summary_fact_refs_in(tx, summary, watermark),
            Err(WorkSummaryError::FactReferenceMismatch)
        ));
    }

    #[test]
    fn summary_fact_refs_match_one_admitted_row_at_the_snapshot() {
        let mut connection = compact_fixture();
        let tx = connection
            .transaction()
            .expect("begin validation transaction");
        let fact = fact_ref();
        assert!(validate_summary_fact_refs_in(&tx, &summary(vec![fact.clone()]), 8).is_ok());

        let mut mismatched = fact.clone();
        mismatched.operation_id = Some("different-operation".to_owned());
        assert_rejected(&tx, &summary(vec![mismatched]), 8);

        let mut mismatched = fact.clone();
        mismatched.observed_at_unix_ns = Some(43);
        assert_rejected(&tx, &summary(vec![mismatched]), 8);

        let mut mismatched = fact.clone();
        mismatched.revision += 1;
        assert_rejected(&tx, &summary(vec![mismatched]), 8);

        let mut mismatched = fact.clone();
        mismatched.event_id = "missing-event".to_owned();
        assert_rejected(&tx, &summary(vec![mismatched]), 8);

        assert_rejected(&tx, &summary(vec![fact.clone()]), 7);
        assert!(matches!(
            validate_summary_fact_refs_in(&tx, &summary(vec![fact]), -1),
            Err(WorkSummaryError::Invalid("snapshot watermark"))
        ));
    }

    #[test]
    fn v2_e05_unchanged_scope_falls_forward_only_to_a_not_newer_pinned_summary() {
        let mut connection = compact_fixture();
        connection
            .execute(
                "UPDATE agenturm_retention_state
                 SET snapshot_offset = 10, minimum_snapshot_id = 10",
                [],
            )
            .expect("exercise nonzero global snapshot offset");
        let other_scope = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin unrelated scope write");
        insert_observation(
            &other_scope,
            ObservationFixture {
                event_id: "other-scope-event",
                revision: 0,
                sequence: 9,
                worker_id: "worker-other",
                turn_id: "turn-other",
                operation_id: "operation-other",
                observed_at: 99,
            },
        );
        other_scope.commit().expect("commit unrelated scope write");

        let snapshot = ReadSnapshot::from(18);
        let stored = pin_summary(summary(vec![fact_ref()]), snapshot);
        store_pinned_summary(&mut connection, stored.clone());

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(19));
        assert_eq!(page.snapshot, ReadSnapshot::from(19));
        assert_eq!(page.summaries.as_slice(), std::slice::from_ref(&stored));
        assert_eq!(page.summaries[0].scope.snapshot_id, Some(snapshot));
        assert_eq!(page.coverage.snapshot_id, Some(snapshot));
        assert_eq!(page.coverage.state, CoverageState::Complete);
        assert_eq!(page.history_watermark, Some(8));
    }

    #[test]
    fn v2_e05_post_summary_scope_change_makes_fallback_unknown() {
        let mut connection = compact_fixture();
        let snapshot = ReadSnapshot::from(8);
        let stored = pin_summary(summary(vec![fact_ref()]), snapshot);
        store_pinned_summary(&mut connection, stored);

        let changed_scope = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin changed scope write");
        insert_observation(
            &changed_scope,
            ObservationFixture {
                event_id: "new-scope-event",
                revision: 0,
                sequence: 9,
                worker_id: WORKER_ID,
                turn_id: TURN_ID,
                operation_id: "operation-new",
                observed_at: 99,
            },
        );
        changed_scope.commit().expect("commit changed scope write");

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.snapshot, ReadSnapshot::from(9));
        assert_eq!(page.history_watermark, None);
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_later_concrete_observation_invalidates_broad_scope_fallback() {
        for (scope_worker, scope_turn, changed_worker, changed_turn) in [
            (None, None, "worker-other", "turn-other"),
            (None, Some(TURN_ID), "worker-other", TURN_ID),
            (Some(WORKER_ID), None, WORKER_ID, "turn-other"),
        ] {
            let mut connection = compact_fixture();
            let stored = broad_pinned_summary(scope_worker, scope_turn, ReadSnapshot::from(8));
            store_pinned_summary(&mut connection, stored.clone());

            let baseline = query_at_or_before_scope(
                &mut connection,
                scope_worker,
                scope_turn,
                ReadSnapshot::from(9),
            );
            assert_eq!(
                baseline.summaries.as_slice(),
                std::slice::from_ref(&stored),
                "broad scope must fall forward before a later observation"
            );

            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .expect("begin broad-scope concrete observation write");
            insert_observation(
                &tx,
                ObservationFixture {
                    event_id: "broad-concrete-event",
                    revision: 0,
                    sequence: 9,
                    worker_id: changed_worker,
                    turn_id: changed_turn,
                    operation_id: "operation-broad-concrete",
                    observed_at: 99,
                },
            );
            tx.commit()
                .expect("commit broad-scope concrete observation");

            let page = query_at_or_before_scope(
                &mut connection,
                scope_worker,
                scope_turn,
                ReadSnapshot::from(9),
            );
            assert!(
                page.summaries.is_empty(),
                "broad scope {scope_worker:?}/{scope_turn:?} must fail closed after concrete observation"
            );
            assert_eq!(page.snapshot, ReadSnapshot::from(9));
            assert_eq!(page.history_watermark, None);
            assert_eq!(page.coverage.state, CoverageState::Unknown);
        }
    }

    #[test]
    fn v2_e05_v4_locator_later_concrete_observation_invalidates_broad_scope_fallback() {
        for (scope_worker, scope_turn, changed_worker, changed_turn) in [
            (None, None, "worker-other", "turn-other"),
            (None, Some(TURN_ID), "worker-other", TURN_ID),
            (Some(WORKER_ID), None, WORKER_ID, "turn-other"),
        ] {
            let mut connection = compact_fixture();
            install_v4_locator_probe_schema(&connection);
            let stored = broad_pinned_summary(scope_worker, scope_turn, ReadSnapshot::from(8));
            store_pinned_summary(&mut connection, stored.clone());

            let baseline = query_at_or_before_scope(
                &mut connection,
                scope_worker,
                scope_turn,
                ReadSnapshot::from(9),
            );
            assert_eq!(
                baseline.summaries.as_slice(),
                std::slice::from_ref(&stored),
                "broad v4 scope must fall forward before a later locator"
            );

            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .expect("begin broad-scope concrete locator write");
            tx.execute(
                "INSERT INTO agenturm_v4_observation_locators
                    (source_key, session_id, event_id, revision, history_sequence,
                     worker_id, turn_id)
                 VALUES (1, 'session-1', 'broad-concrete-event', 0, 9, ?1, ?2)",
                params![changed_worker, changed_turn],
            )
            .expect("record broad-scope concrete observation locator");
            tx.execute(
                "UPDATE agenturm_v4_locator_manifest SET locator_count = 2 WHERE source_key = 1",
                [],
            )
            .expect("keep source locator manifest complete");
            tx.commit().expect("commit broad-scope concrete locator");

            let page = query_at_or_before_scope(
                &mut connection,
                scope_worker,
                scope_turn,
                ReadSnapshot::from(9),
            );
            assert!(
                page.summaries.is_empty(),
                "broad v4 scope {scope_worker:?}/{scope_turn:?} must fail closed after concrete locator"
            );
            assert_eq!(page.snapshot, ReadSnapshot::from(9));
            assert_eq!(page.history_watermark, None);
            assert_eq!(page.coverage.state, CoverageState::Unknown);
        }
    }

    #[test]
    fn v2_e05_v4_locator_proves_scope_change_even_when_revision_moves_out() {
        let mut connection = compact_fixture();
        install_v4_locator_probe_schema(&connection);
        let stored = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(8));
        store_pinned_summary(&mut connection, stored);

        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin v4 correction locator write");
        tx.execute(
            "INSERT INTO agenturm_v4_observation_locators
                (source_key, session_id, event_id, revision, history_sequence,
                 worker_id, turn_id)
             VALUES (1, 'session-1', 'event-1', 3, 9, 'worker-other', 'turn-other')",
            [],
        )
        .expect("record correction moved out of the selected scope");
        tx.execute(
            "UPDATE agenturm_v4_locator_manifest SET locator_count = 2 WHERE source_key = 1",
            [],
        )
        .expect("keep source locator manifest complete");
        tx.commit().expect("commit v4 correction locator write");

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_later_pinned_summary_never_answers_an_older_global_pin() {
        let mut connection = compact_fixture();
        let later = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(10));
        store_pinned_summary(&mut connection, later);

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.snapshot, ReadSnapshot::from(9));
        assert_eq!(page.history_watermark, None);
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_unpinned_current_summary_does_not_prove_historical_scope_validity() {
        let mut connection = compact_fixture();
        let stored = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(8));
        store_pinned_summary(&mut connection, stored);
        store_pinned_summary(&mut connection, summary(vec![fact_ref()]));

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_retention_floor_past_summary_makes_fallback_unknown() {
        let mut connection = compact_fixture();
        let stored = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(8));
        store_pinned_summary(&mut connection, stored);
        connection
            .execute(
                "UPDATE agenturm_retention_state SET minimum_snapshot_id = 9",
                [],
            )
            .expect("expire the candidate summary's global snapshot");

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_every_cited_fact_is_revalidated_at_the_requested_snapshot() {
        let mut connection = compact_fixture();
        let second_fact = fact_ref_for("event-2", 0, "operation-2", 43);
        let setup = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin second admitted fact write");
        insert_observation(
            &setup,
            ObservationFixture {
                event_id: "event-2",
                revision: 0,
                sequence: 8,
                worker_id: WORKER_ID,
                turn_id: TURN_ID,
                operation_id: "operation-2",
                observed_at: 43,
            },
        );
        setup.commit().expect("commit second admitted fact");

        let stored = pin_summary(
            summary(vec![fact_ref(), second_fact]),
            ReadSnapshot::from(8),
        );
        store_pinned_summary(&mut connection, stored);

        let invalidate_one_reference = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin cited fact removal");
        invalidate_one_reference
            .execute(
                "DELETE FROM agenturm_observations WHERE event_id = 'event-2'",
                [],
            )
            .expect("remove one cited fact to model unavailable history");
        invalidate_one_reference
            .commit()
            .expect("commit cited fact removal");

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
        assert_eq!(page.history_watermark, None);
    }

    #[test]
    fn v2_e05_external_operator_task_input_is_not_reused_without_its_own_proof() {
        use agenturm_kernel::work_summary::{TaskOrigin, WorkTask};

        let mut connection = compact_fixture();
        let mut stored = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(8));
        stored.task = SummaryValue::Known(WorkTask {
            title: Some("Operator task".to_owned()),
            origin: TaskOrigin::OperatorTask,
            reference: None,
            completed: Some(false),
            archived: Some(false),
        });
        store_pinned_summary(&mut connection, stored);

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn v2_e05_missing_retention_or_history_proof_returns_unknown() {
        let mut connection = Connection::open_in_memory().expect("open incomplete proof database");
        connection
            .execute_batch(SCHEMA_FRAGMENT)
            .expect("install work-summary fragment without compact history");
        let stored = pin_summary(summary(vec![fact_ref()]), ReadSnapshot::from(8));
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .expect("begin pinned summary write without proof tables");
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(stored))
            .expect("store pinned summary without proof tables");
        tx.commit()
            .expect("commit pinned summary without proof tables");

        let page = query_at_or_before(&mut connection, ReadSnapshot::from(9));
        assert!(page.summaries.is_empty());
        assert_eq!(page.coverage.state, CoverageState::Unknown);
    }

    #[test]
    fn summary_fact_refs_reject_mismatched_or_ambiguous_compact_rows() {
        let mut connection = compact_fixture();
        let tx = connection
            .transaction()
            .expect("begin validation transaction");
        let summary = summary(vec![fact_ref()]);

        tx.execute(
            "UPDATE agenturm_observations SET worker_id = 'different-worker'",
            [],
        )
        .expect("change admitted worker identity");
        assert_rejected(&tx, &summary, 8);
        tx.execute(
            "UPDATE agenturm_observations SET worker_id = ?1",
            [WORKER_ID],
        )
        .expect("restore admitted worker identity");

        tx.execute(
            "UPDATE agenturm_v2_session_keys SET session_id = ?1",
            [b"different-session".as_slice()],
        )
        .expect("change compact session identity");
        assert_rejected(&tx, &summary, 8);
        tx.execute(
            "UPDATE agenturm_v2_session_keys SET session_id = ?1",
            [SESSION_ID.as_bytes()],
        )
        .expect("restore compact session identity");

        tx.execute(
            "INSERT INTO agenturm_observations
             SELECT * FROM agenturm_observations",
            [],
        )
        .expect("insert ambiguous duplicate");
        assert_rejected(&tx, &summary, 8);
    }
}
