//! Isolated compact-v3 storage contract for provider-neutral work summaries.
//!
//! These helpers borrow the orchestrator's validated transaction. They do not
//! open, authorize, begin, commit or roll back a database transaction. Shared
//! admission/correction, retention, maintenance, grant checks and read-fence
//! integration remain owned by the orchestrator.

#![allow(dead_code)]

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::work_summary::{
    ActionSummary, EvidenceCoverage, FactRef, RecordedLifecycle, ReportedChangesSummary,
    SummaryValue, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION, WorkSummary,
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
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
pub(crate) struct WorkSummaryScopeKey {
    pub(crate) source_id: agenturm_kernel::ExtensionId,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum WorkSummaryUpdate {
    Upsert(WorkSummary),
    /// A corrected scope can disappear. Keep its watermark tombstone so an
    /// older replay cannot resurrect it.
    Remove {
        scope: WorkSummaryScopeKey,
        history_watermark: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkSummaryQuery {
    pub(crate) source_id: agenturm_kernel::ExtensionId,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkSummaryPage {
    pub(crate) summaries: Vec<WorkSummary>,
    pub(crate) coverage: EvidenceCoverage,
    pub(crate) history_watermark: Option<u64>,
    pub(crate) snapshot: ReadSnapshot,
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
    let Some(summary_json) = stored.summary_json else {
        return Ok(WorkSummaryPage {
            summaries: Vec::new(),
            coverage: unknown_coverage(Some(snapshot)),
            history_watermark: Some(watermark),
            snapshot,
        });
    };
    let coverage_json = stored
        .coverage_json
        .ok_or(WorkSummaryError::CorruptStoredSummary(
            "active row is missing coverage",
        ))?;
    let summary_digest = stored
        .summary_digest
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
    let summary: WorkSummary = serde_json::from_str(&summary_json)
        .map_err(|_| WorkSummaryError::CorruptStoredSummary("summary JSON is invalid"))?;
    let encoded = encode_summary(&summary)?;
    if encoded.scope != scope
        || encoded.snapshot_id != Some(snapshot)
        || encoded.watermark != stored.watermark
        || encoded.coverage_json.as_deref() != Some(coverage_json.as_str())
        || encoded.summary_digest.as_deref() != Some(summary_digest.as_slice())
    {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "stored scope, coverage, watermark or digest disagrees",
        ));
    }
    if summary.evidence_coverage.snapshot_id != Some(snapshot) || watermark > snapshot.watermark() {
        return Err(WorkSummaryError::CorruptStoredSummary(
            "summary does not fit the requested snapshot",
        ));
    }
    Ok(WorkSummaryPage {
        coverage: summary.evidence_coverage.clone(),
        summaries: vec![summary],
        history_watermark: Some(watermark),
        snapshot,
    })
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

fn update_params(
    update: &EncodedSummary,
) -> (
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
) {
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
