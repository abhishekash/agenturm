//! Atomic compact observation admission for the opt-in Storage V2 candidate.
//!
//! This module is self-contained over `rusqlite`, `agenturm_kernel` and the
//! public V2 identity, receipt and kind contracts. It is intentionally not
//! wired into production admission dispatch or automatic V2 enablement: the
//! orchestrator owns registration, schema-36 composition and dispatch.
//!
//! One caller-owned Immediate writer transaction performs all validation,
//! identity interning (`v2_identity`), receipt/history batch allocation
//! (`v2_receipts`), compact observation writes, projections, private content
//! receipt proofs, retired checkpoint metadata, source cursor updates and
//! snapshot watermark checks. Any validation, conflict, retention or injected
//! failure rolls back the complete transaction.

#![allow(dead_code)]

use super::v2_identity::{self, IdentityError, SourceKey};
use super::v2_kind::{self, KindCodeError};
use super::v2_receipts::{
    self, AdmissionOutcome, HistorySequence, ObservationReference, ReceiptError, ReceiptRecord,
    RecordOutcome, Sha256Digest,
};
use super::{
    ObservationBatch, ObservationIdentity, ObservationKind, StoreError, StoredObservation,
    StoredScope,
};
use agenturm_kernel::{
    ExtensionId, Observation as KernelObservation,
    ObservationIdentity as KernelObservationIdentity, ObservationScope as KernelObservationScope,
    ReadIncarnation, ReadSnapshot,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum byte length of an external request identifier, matching the store.
pub const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_DURABLE_SNAPSHOT_OBSERVATIONS: usize = agenturm_kernel::MAX_DURABLE_SNAPSHOT_OBSERVATIONS;
const REQUEST_INDEX_PAGE_ROWS: usize = 4096;
const CONTENT_PROOF_MAX_FIELDS: usize = 6;

/// Compact observation, identity-key, receipt-reference and projection schema
/// proposed for the opt-in V2 candidate fixture.
///
/// The receipt/history/retired observation definitions stay identical to the
/// C03 schema fragment; the observation table adds C02 source/session keys and
/// C04 stable kind/state codes while retaining external event ID and revision.
pub const SCHEMA_FRAGMENT: &str = r#"
CREATE TABLE agenturm_store_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    batch_digest BLOB NOT NULL
        CHECK (typeof(batch_digest) = 'blob' AND length(batch_digest) = 32),
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
);

CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0
        CHECK (admitted_at_unix_ns >= 0),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
);

CREATE TABLE agenturm_observations (
    source_key INTEGER NOT NULL
        REFERENCES agenturm_v2_source_keys(source_key),
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    history_sequence INTEGER NOT NULL
        CHECK (typeof(history_sequence) = 'integer' AND history_sequence > 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    scope TEXT NOT NULL CHECK (scope IN ('source', 'session')),
    session_key INTEGER REFERENCES agenturm_v2_session_keys(session_key),
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    kind_json TEXT NOT NULL,
    kind_code INTEGER NOT NULL CHECK (kind_code > 0),
    state_code INTEGER CHECK (state_code IS NULL OR state_code > 0),
    CHECK ((scope = 'source' AND session_key IS NULL AND worker_id IS NULL
            AND turn_id IS NULL AND operation_id IS NULL)
        OR (scope = 'session' AND session_key IS NOT NULL)),
    CHECK ((kind_code = 9 AND state_code IS NOT NULL)
        OR (kind_code <> 9 AND state_code IS NULL)),
    PRIMARY KEY (source_key, event_id, revision),
    FOREIGN KEY (history_sequence) REFERENCES agenturm_history_batches(sequence)
        DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_key, observed_at_unix_ns, event_id, revision);

CREATE TABLE agenturm_retired_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    PRIMARY KEY (source_id, event_id, revision)
);

CREATE TABLE agenturm_source_state (
    source_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
);

CREATE TABLE agenturm_retention_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
    snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
    minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
);

CREATE TABLE agenturm_content_cursor_proofs (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES agenturm_ingest_receipts(request_id),
    cursor TEXT NOT NULL
);

CREATE TABLE agenturm_session_summaries (
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    last_activity_unix_ns INTEGER NOT NULL,
    observation_count INTEGER NOT NULL CHECK (observation_count > 0),
    latest_sequence INTEGER NOT NULL,
    PRIMARY KEY (source_id, session_id)
);

CREATE INDEX agenturm_session_summaries_by_activity
    ON agenturm_session_summaries (last_activity_unix_ns DESC, source_id DESC, session_id DESC);

CREATE TABLE agenturm_request_index (
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    turn_id TEXT,
    worker_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('approval', 'user_input')),
    reason TEXT NOT NULL,
    request_id TEXT,
    valid_from INTEGER NOT NULL CHECK (valid_from >= 0),
    valid_until INTEGER CHECK (valid_until > valid_from),
    PRIMARY KEY (source_id, session_id, event_id, valid_from)
);

CREATE UNIQUE INDEX agenturm_request_index_active
    ON agenturm_request_index (source_id, session_id, event_id) WHERE valid_until IS NULL;

CREATE INDEX agenturm_request_index_closed
    ON agenturm_request_index (valid_until) WHERE valid_until IS NOT NULL;

CREATE INDEX agenturm_request_index_by_age
    ON agenturm_request_index ((observed_at_unix_ns=0), observed_at_unix_ns,
                               source_id, session_id, event_id, revision);

CREATE TABLE agenturm_request_index_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    ready INTEGER NOT NULL CHECK (ready IN (0, 1)),
    ready_from INTEGER NOT NULL CHECK (ready_from >= 0),
    legacy_watermark INTEGER NOT NULL CHECK (legacy_watermark >= 0),
    position TEXT,
    end_position TEXT
);
"#;

#[derive(Debug)]
pub enum AdmissionError {
    Invalid(&'static str),
    RequestConflict,
    StaleCursor,
    EventConflict { event_id: String },
    CorruptState(&'static str),
    InjectedFailure,
    ExpiredHistorySnapshot { minimum_snapshot_id: ReadSnapshot },
    SnapshotReplaced,
    Receipt(ReceiptError),
    Kind(KindCodeError),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
}

impl Display for AdmissionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid compact admission: {message}"),
            Self::RequestConflict => {
                formatter.write_str("request ID was reused with a different batch digest or source")
            }
            Self::StaleCursor => formatter.write_str("source cursor is stale"),
            Self::EventConflict { event_id } => {
                write!(
                    formatter,
                    "event ID was reused with different content: {event_id}"
                )
            }
            Self::CorruptState(message) => write!(formatter, "corrupt compact state: {message}"),
            Self::InjectedFailure => formatter.write_str("injected admission failure"),
            Self::ExpiredHistorySnapshot {
                minimum_snapshot_id,
            } => {
                write!(formatter, "history snapshot expired: {minimum_snapshot_id}")
            }
            Self::SnapshotReplaced => {
                formatter.write_str("history snapshot belongs to another history")
            }
            Self::Receipt(error) => Display::fmt(error, formatter),
            Self::Kind(error) => Display::fmt(error, formatter),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Serialization(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for AdmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Receipt(error) => Some(error),
            Self::Kind(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for AdmissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for AdmissionError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<KindCodeError> for AdmissionError {
    fn from(error: KindCodeError) -> Self {
        Self::Kind(error)
    }
}

impl From<ReceiptError> for AdmissionError {
    fn from(error: ReceiptError) -> Self {
        match error {
            ReceiptError::ReceiptConflict => Self::RequestConflict,
            ReceiptError::EventConflict { event_id } => Self::EventConflict { event_id },
            ReceiptError::MissingHistoryBatch { .. } => {
                Self::CorruptState("receipt has no history batch")
            }
            ReceiptError::InvalidBatch(_) => Self::Invalid("invalid compact admission batch"),
            ReceiptError::InvalidTimestamp(_) => Self::Invalid("timestamp is invalid or negative"),
            ReceiptError::InvalidEventCount(_) => Self::Invalid("event count is invalid"),
            other => Self::Receipt(other),
        }
    }
}

fn map_identity(error: IdentityError) -> AdmissionError {
    match error {
        IdentityError::InvalidSourceId => AdmissionError::Invalid("source ID"),
        IdentityError::InvalidSessionId => AdmissionError::Invalid("session ID"),
        IdentityError::Sqlite(error) => AdmissionError::Sqlite(error),
        IdentityError::UnknownSourceKey
        | IdentityError::UnknownSessionKey
        | IdentityError::CorruptStoredIdentity
        | IdentityError::InvalidSchema
        | IdentityError::InvalidBackfillRows
        | IdentityError::MeasurementUnavailable => {
            AdmissionError::CorruptState("stored identity dictionary is invalid")
        }
    }
}

fn map_batch_error(error: StoreError) -> AdmissionError {
    match error {
        StoreError::Invalid(message) => AdmissionError::Invalid(message),
        StoreError::RequestConflict => AdmissionError::RequestConflict,
        StoreError::StaleCursor => AdmissionError::StaleCursor,
        StoreError::EventConflict { event_id } => AdmissionError::EventConflict { event_id },
        StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        StoreError::SnapshotReplaced => AdmissionError::SnapshotReplaced,
        StoreError::Sqlite(error) => AdmissionError::Sqlite(error),
        StoreError::Serialization(error) => AdmissionError::Serialization(error),
        _ => AdmissionError::Invalid("invalid observation batch"),
    }
}

fn corrupt_identity() -> AdmissionError {
    AdmissionError::CorruptState("stored identity dictionary value is corrupt")
}

fn validate_identifier(
    value: &str,
    max_bytes: usize,
    label: &'static str,
) -> Result<(), AdmissionError> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
    {
        return Err(AdmissionError::Invalid(label));
    }
    Ok(())
}

/// Creates the compact candidate fixture schema: C02 identity dictionaries,
/// C03-compatible receipts/history/retired observations, compact observations
/// and the affected projection/state tables.
pub fn create_schema(connection: &Connection) -> Result<(), AdmissionError> {
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    v2_identity::create_schema(connection).map_err(map_identity)?;
    connection.execute_batch(SCHEMA_FRAGMENT)?;
    connection.execute(
        "INSERT INTO agenturm_retention_state
            (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
         VALUES (1, 0, 0, 0)",
        [],
    )?;
    connection.execute(
        "INSERT INTO agenturm_request_index_state
            (singleton, ready, ready_from, legacy_watermark, position, end_position)
         VALUES (1, 1, 0, 0, NULL, NULL)",
        [],
    )?;
    Ok(())
}

/// Validates the compact schema objects and required initialization rows.
pub fn validate_schema(connection: &Connection) -> Result<(), AdmissionError> {
    v2_identity::validate_schema(connection).map_err(map_identity)?;
    for table in [
        "agenturm_store_meta",
        "agenturm_ingest_receipts",
        "agenturm_history_batches",
        "agenturm_observations",
        "agenturm_retired_observations",
        "agenturm_source_state",
        "agenturm_retention_state",
        "agenturm_content_cursor_proofs",
        "agenturm_session_summaries",
        "agenturm_request_index",
        "agenturm_request_index_state",
    ] {
        let exists: bool = connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1
             )",
            [table],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(AdmissionError::CorruptState(
                "compact admission schema is incomplete",
            ));
        }
    }
    for index in [
        "agenturm_observations_by_session",
        "agenturm_session_summaries_by_activity",
        "agenturm_request_index_active",
        "agenturm_request_index_closed",
        "agenturm_request_index_by_age",
    ] {
        let exists: bool = connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = ?1
             )",
            [index],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(AdmissionError::CorruptState(
                "compact admission schema is incomplete",
            ));
        }
    }
    let mut statement = connection.prepare("PRAGMA table_info(agenturm_observations)")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let expected = [
        "source_key",
        "event_id",
        "revision",
        "history_sequence",
        "event_digest",
        "scope",
        "session_key",
        "worker_id",
        "turn_id",
        "operation_id",
        "observed_at_unix_ns",
        "kind_json",
        "kind_code",
        "state_code",
    ];
    if columns != expected {
        return Err(AdmissionError::CorruptState(
            "compact observation schema is invalid",
        ));
    }
    let retention_rows: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_retention_state WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    let request_state_rows: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_request_index_state WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    if retention_rows != 1 || request_state_rows != 1 {
        return Err(AdmissionError::CorruptState(
            "compact admission state is not initialized",
        ));
    }
    Ok(())
}

fn batch_admission_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .unwrap_or(0)
}

fn observation_age_time(
    observation: &StoredObservation,
    observed_at: i64,
    admitted_at: i64,
) -> i64 {
    if observed_at == 0
        && observation.revision == 0
        && observation.identity.scope == StoredScope::Session
        && observation.identity.turn_id.is_none()
        && observation.identity.operation_id.is_none()
        && matches!(
            &observation.kind,
            ObservationKind::Activity { category } if category == "session_discovered"
        )
    {
        admitted_at
    } else {
        observed_at
    }
}

fn receipt_head(connection: &Connection) -> Result<i64, AdmissionError> {
    let history: i64 = connection.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
        [],
        |row| row.get(0),
    )?;
    let eval_exists: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_schema
             WHERE type = 'table' AND name = 'agenturm_eval_detail_admissions'
         )",
        [],
        |row| row.get(0),
    )?;
    let eval = if eval_exists {
        connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_eval_detail_admissions",
            [],
            |row| row.get::<_, i64>(0),
        )?
    } else {
        0
    };
    let head = history.max(eval);
    if head < 0 {
        return Err(AdmissionError::CorruptState(
            "history receipt head is invalid",
        ));
    }
    Ok(head)
}

fn snapshot_id(receipt_sequence: i64, offset: i64) -> Result<i64, AdmissionError> {
    receipt_sequence
        .checked_add(offset)
        .ok_or(AdmissionError::Invalid("history snapshot ID is exhausted"))
}

/// Allocates one explicit history batch sequence past the global snapshot
/// watermark domain, validating the retention offset for overflow.
pub fn allocate_history_sequence(
    connection: &Connection,
) -> Result<HistorySequence, AdmissionError> {
    let next = receipt_head(connection)?
        .checked_add(1)
        .ok_or(AdmissionError::Invalid("history snapshot ID is exhausted"))?;
    let retention = read_retention_state(connection)?;
    snapshot_id(next, retention.snapshot_offset)?;
    HistorySequence::new(next).map_err(AdmissionError::from)
}

#[derive(Clone, Copy, Debug)]
struct RetentionState {
    cutoff_unix_ns: i64,
    snapshot_offset: i64,
    minimum_snapshot_id: i64,
}

fn read_retention_state(connection: &Connection) -> Result<RetentionState, AdmissionError> {
    connection
        .query_row(
            "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| {
                Ok(RetentionState {
                    cutoff_unix_ns: row.get(0)?,
                    snapshot_offset: row.get(1)?,
                    minimum_snapshot_id: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or(AdmissionError::CorruptState(
            "retention state is not initialized",
        ))
}

fn read_incarnation(connection: &Connection) -> Result<Option<ReadIncarnation>, AdmissionError> {
    let value: Option<String> = connection
        .query_row(
            "SELECT CASE WHEN typeof(value) = 'text' AND length(CAST(value AS BLOB)) = 32
                          THEN value ELSE '' END
             FROM agenturm_store_meta WHERE key = 'read_incarnation'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| {
            value
                .parse::<ReadIncarnation>()
                .map_err(|_| AdmissionError::Invalid("history read incarnation is invalid"))
        })
        .transpose()
}

/// Resolves a requested or current snapshot exactly like the baseline receipt
/// watermark plus retention offset, failing closed on expired/replaced/future
/// tokens.
pub fn resolve_compact_snapshot(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64), AdmissionError> {
    let incarnation = read_incarnation(connection)?;
    if requested.is_some_and(|id| id.incarnation() != incarnation) {
        return Err(AdmissionError::SnapshotReplaced);
    }
    let state = read_retention_state(connection)?;
    let newest = snapshot_id(receipt_head(connection)?, state.snapshot_offset)?;
    let selected = requested
        .map(|snapshot| {
            i64::try_from(snapshot.watermark())
                .map_err(|_| AdmissionError::Invalid("query snapshot ID is invalid"))
        })
        .transpose()?
        .unwrap_or(newest);
    if selected > newest {
        return Err(AdmissionError::Invalid(
            "query snapshot ID is from the future",
        ));
    }
    if selected < state.minimum_snapshot_id {
        return Err(AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id: ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation),
        });
    }
    let watermark = selected - state.snapshot_offset;
    Ok((ReadSnapshot::new(selected as u64, incarnation), watermark))
}

fn prior_event_digest(
    connection: &Connection,
    source_key: Option<SourceKey>,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<Sha256Digest>, AdmissionError> {
    if let Some(source_key) = source_key {
        let compact: Option<Sha256Digest> = connection
            .query_row(
                "SELECT event_digest FROM agenturm_observations
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_key.sql_value(), event_id, i64::from(revision)],
                |row| row.get(0),
            )
            .optional()?;
        if compact.is_some() {
            return Ok(compact);
        }
    }
    let retired: Option<Sha256Digest> = connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_id, event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(retired)
}

fn needs_content_proof(observation: &StoredObservation) -> bool {
    matches!(
        &observation.kind,
        ObservationKind::Message { role } if role == "user"
    ) || matches!(
        &observation.kind,
        ObservationKind::Tool { category, .. } if category == "shell"
    ) || matches!(
        &observation.kind,
        ObservationKind::McpCall { .. }
            | ObservationKind::FileEdit(_)
            | ObservationKind::FileChange(_)
    )
}

fn needs_request_index(observation: &StoredObservation) -> bool {
    observation.revision > 0
        || matches!(
            &observation.kind,
            ObservationKind::NativeRequest(_)
                | ObservationKind::PermissionDecision(_)
                | ObservationKind::Lifecycle { .. }
        )
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn jsonl_receipt_proof(native: &str) -> Option<String> {
    let fields: Vec<_> = native.splitn(7, ':').collect();
    if fields.len() != 7
        || fields[..3]
            .iter()
            .any(|value| value.parse::<u64>().is_err())
        || fields[3..6].iter().any(|value| !valid_digest(value))
    {
        return None;
    }
    Some(format!("v2:{}:", fields[..6].join(":")))
}

fn sqlite_receipt_proof(native: &str, skip: usize) -> Option<String> {
    let fields: Vec<_> = native.split(':').skip(skip).collect();
    if !(1..=CONTENT_PROOF_MAX_FIELDS).contains(&fields.len())
        || fields.iter().any(|value| !valid_digest(value))
    {
        return None;
    }
    Some(format!("oc4:{}", fields.join(":")))
}

fn record_content_cursor_proof(
    connection: &Connection,
    request_id: &str,
    cursor: &str,
) -> Result<(), AdmissionError> {
    let proof = if let Some(native) = cursor.strip_prefix("v2:") {
        jsonl_receipt_proof(native)
    } else if let Some(native) = cursor
        .strip_prefix("oc4:")
        .or_else(|| cursor.strip_prefix("oc5:"))
    {
        sqlite_receipt_proof(native, 12)
    } else if let Some(native) = cursor.strip_prefix("oc6:") {
        sqlite_receipt_proof(native, 4)
    } else {
        None
    };
    let Some(proof) = proof else {
        return Ok(());
    };
    connection.execute(
        "INSERT INTO agenturm_content_cursor_proofs(request_id, cursor) VALUES (?1, ?2)",
        params![request_id, proof],
    )?;
    Ok(())
}

#[derive(Default)]
struct SessionDelta {
    count: i64,
    timestamp: i64,
}

type RawIndexRow = (
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    String,
    i64,
    Option<i64>,
);

#[derive(Debug, Eq, PartialEq)]
struct IndexedRequest {
    revision: u32,
    timestamp: i64,
    turn_id: Option<String>,
    worker_id: Option<String>,
    kind: String,
    reason: String,
    request_id: Option<String>,
}

fn decode_source_identity(
    connection: &Connection,
    stored_key: i64,
    bytes: Vec<u8>,
) -> Result<(SourceKey, String), AdmissionError> {
    let value = String::from_utf8(bytes).map_err(|_| corrupt_identity())?;
    v2_identity::validate_source_id(&value).map_err(|_| corrupt_identity())?;
    let key = v2_identity::lookup_source(connection, &value)
        .map_err(map_identity)?
        .ok_or_else(corrupt_identity)?;
    if key.sql_value() != stored_key {
        return Err(corrupt_identity());
    }
    let reverse = v2_identity::source_id(connection, key).map_err(map_identity)?;
    if reverse != value {
        return Err(corrupt_identity());
    }
    Ok((key, reverse))
}

fn decode_session_identity(
    connection: &Connection,
    source_key: SourceKey,
    stored_key: Option<i64>,
    bytes: Option<Vec<u8>>,
) -> Result<Option<String>, AdmissionError> {
    match (stored_key, bytes) {
        (None, None) => Ok(None),
        (Some(stored_key), Some(bytes)) => {
            let value = String::from_utf8(bytes).map_err(|_| corrupt_identity())?;
            v2_identity::validate_session_id(&value).map_err(|_| corrupt_identity())?;
            let key = v2_identity::lookup_session(connection, source_key, &value)
                .map_err(map_identity)?
                .ok_or_else(corrupt_identity)?;
            if key.sql_value() != stored_key {
                return Err(corrupt_identity());
            }
            let reverse =
                v2_identity::session_id(connection, source_key, key).map_err(map_identity)?;
            if reverse != value {
                return Err(corrupt_identity());
            }
            Ok(Some(reverse))
        }
        _ => Err(corrupt_identity()),
    }
}

fn affected_request_sessions(
    connection: &Connection,
    source_key: SourceKey,
    event_ids: &[String],
) -> Result<Vec<String>, AdmissionError> {
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let events_json = serde_json::to_string(event_ids)?;
    let mut statement = connection.prepare(
        "SELECT DISTINCT o.session_key, ss.session_id
         FROM json_each(?2) AS event
         CROSS JOIN agenturm_observations AS o
         JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.source_key = ?1 AND o.event_id = event.value
           AND o.scope = 'session' AND o.session_key IS NOT NULL
           AND o.kind_code IN (?3, ?4, ?5)
         ORDER BY ss.session_id",
    )?;
    let raw = statement
        .query_map(
            params![
                source_key.sql_value(),
                events_json,
                v2_kind::KIND_CODE_LIFECYCLE,
                v2_kind::KIND_CODE_NATIVE_REQUEST,
                v2_kind::KIND_CODE_PERMISSION_DECISION
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut sessions = Vec::with_capacity(raw.len());
    for (key, bytes) in raw {
        let session = decode_session_identity(connection, source_key, Some(key), Some(bytes))?
            .ok_or_else(corrupt_identity)?;
        if !sessions.contains(&session) {
            sessions.push(session);
        }
    }
    sessions.sort();
    Ok(sessions)
}

fn read_request_index_observations(
    connection: &Connection,
    source_key: SourceKey,
    session_key: i64,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<Vec<KernelObservation>, AdmissionError> {
    let harness_id = ExtensionId::parse(source_id)
        .map_err(|_| AdmissionError::CorruptState("stored source ID is invalid"))?;
    let page_limit = i64::try_from(REQUEST_INDEX_PAGE_ROWS)
        .map_err(|_| AdmissionError::Invalid("request index page limit is invalid"))?;
    let mut observations = Vec::new();
    let mut before: Option<(i64, String, i64)> = None;
    loop {
        let mut raw_rows: Vec<RawIndexRow> = Vec::new();
        if let Some((before_time, before_event, before_revision)) = before.take() {
            let mut statement = connection.prepare(
                "SELECT event_id, revision, worker_id, turn_id, operation_id,
                        observed_at_unix_ns, kind_json, kind_code, state_code
                 FROM agenturm_observations
                 WHERE source_key = ?1 AND session_key = ?2 AND history_sequence <= ?3
                   AND (observed_at_unix_ns, event_id, revision) < (?4, ?5, ?6)
                 ORDER BY observed_at_unix_ns DESC, event_id DESC, revision DESC
                 LIMIT ?7",
            )?;
            let rows = statement.query_map(
                params![
                    source_key.sql_value(),
                    session_key,
                    sequence,
                    before_time,
                    before_event,
                    before_revision,
                    page_limit
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                    ))
                },
            )?;
            for row in rows {
                raw_rows.push(row?);
            }
        } else {
            let mut statement = connection.prepare(
                "SELECT event_id, revision, worker_id, turn_id, operation_id,
                        observed_at_unix_ns, kind_json, kind_code, state_code
                 FROM agenturm_observations
                 WHERE source_key = ?1 AND session_key = ?2 AND history_sequence <= ?3
                 ORDER BY observed_at_unix_ns DESC, event_id DESC, revision DESC
                 LIMIT ?4",
            )?;
            let rows = statement.query_map(
                params![source_key.sql_value(), session_key, sequence, page_limit],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                    ))
                },
            )?;
            for row in rows {
                raw_rows.push(row?);
            }
        }
        let row_count = raw_rows.len();
        let mut last_key = None;
        for (
            event_id,
            revision,
            worker_id,
            turn_id,
            operation_id,
            observed_at,
            kind_json,
            kind_code,
            state_code,
        ) in raw_rows
        {
            let kind = v2_kind::decode_kind_fields(kind_code, state_code, &kind_json)?;
            let revision = u32::try_from(revision)
                .map_err(|_| AdmissionError::CorruptState("stored revision is invalid"))?;
            let observed_at = u64::try_from(observed_at)
                .map_err(|_| AdmissionError::CorruptState("stored timestamp is invalid"))?;
            observations.push(KernelObservation {
                harness_id: harness_id.clone(),
                event_id: event_id.clone(),
                revision,
                identity: KernelObservationIdentity {
                    scope: KernelObservationScope::Session,
                    session_id: Some(session_id.to_owned()),
                    worker_id,
                    turn_id,
                    operation_id,
                },
                observed_at_unix_ns: observed_at,
                kind,
            });
            last_key = Some((
                i64::try_from(observed_at)
                    .map_err(|_| AdmissionError::Invalid("timestamp exceeds SQLite INTEGER"))?,
                event_id,
                i64::from(revision),
            ));
        }
        if row_count < REQUEST_INDEX_PAGE_ROWS {
            break;
        }
        before = last_key;
        if before.is_none() {
            break;
        }
    }
    Ok(observations)
}

fn rebuild_request_index_session(
    connection: &Connection,
    source_key: SourceKey,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<(), AdmissionError> {
    let session_key = v2_identity::lookup_session(connection, source_key, session_id)
        .map_err(map_identity)?
        .ok_or_else(|| AdmissionError::CorruptState("affected session key is missing"))?;
    let observations = read_request_index_observations(
        connection,
        source_key,
        session_key.sql_value(),
        source_id,
        session_id,
        sequence,
    )?;
    let mut next = BTreeMap::new();
    for row in super::request_projection::pending_requests(&observations) {
        let indexed = IndexedRequest {
            revision: row.revision,
            timestamp: i64::try_from(row.timestamp)
                .map_err(|_| AdmissionError::Invalid("request timestamp exceeds SQLite INTEGER"))?,
            turn_id: row.owner.turn_id,
            worker_id: row.owner.worker_id,
            kind: row.kind.as_str().to_owned(),
            reason: row.reason.to_owned(),
            request_id: row.request_id,
        };
        next.insert(row.event_id, indexed);
    }
    let current = connection
        .prepare(
            "SELECT event_id, revision, observed_at_unix_ns, turn_id, worker_id,
                    kind, reason, request_id, valid_from
             FROM agenturm_request_index
             WHERE source_id = ?1 AND session_id = ?2 AND valid_until IS NULL",
        )?
        .query_map(params![source_id, session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                IndexedRequest {
                    revision: row.get(1)?,
                    timestamp: row.get(2)?,
                    turn_id: row.get(3)?,
                    worker_id: row.get(4)?,
                    kind: row.get(5)?,
                    reason: row.get(6)?,
                    request_id: row.get(7)?,
                },
                row.get::<_, i64>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (event, row, start) in current {
        if next.get(&event) == Some(&row) {
            next.remove(&event);
            continue;
        }
        if start == sequence {
            connection
                .prepare(
                    "DELETE FROM agenturm_request_index
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start])?;
        } else {
            connection
                .prepare(
                    "UPDATE agenturm_request_index SET valid_until = ?5
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start, sequence])?;
        }
    }
    for (event, row) in next {
        connection
            .prepare(
                "INSERT INTO agenturm_request_index
                    (source_id, session_id, event_id, revision, observed_at_unix_ns,
                     turn_id, worker_id, kind, reason, request_id, valid_from)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?
            .execute(params![
                source_id,
                session_id,
                event,
                row.revision,
                row.timestamp,
                row.turn_id,
                row.worker_id,
                row.kind,
                row.reason,
                row.request_id,
                sequence
            ])?;
    }
    Ok(())
}

struct PreparedObservation<'a> {
    observation: &'a StoredObservation,
    event_digest: Sha256Digest,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    timestamp: i64,
    retained: bool,
    duplicate: bool,
}

/// Atomically admits one validated observation batch inside a caller-owned
/// Immediate write transaction. On any error the caller must roll back (or
/// drop) the transaction; the top-level `admit_compact_batch` does so.
pub fn admit_compact_batch_in(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    let validated = ObservationBatch::new_deterministic(
        batch.source_id.clone(),
        batch.expected_cursor.clone(),
        batch.next_cursor.clone(),
        batch.observations.clone(),
    )
    .map_err(map_batch_error)?;
    validate_identifier(&batch.request_id, MAX_REQUEST_ID_BYTES, "request ID")?;
    let digest = v2_receipts::batch_digest(
        &batch.source_id,
        batch.expected_cursor.as_deref(),
        &batch.next_cursor,
        &batch.observations,
        |observation| (observation.event_id.as_str(), observation.revision),
    )?;
    if digest.to_legacy_hex() != validated.request_id {
        return Err(AdmissionError::CorruptState(
            "canonical batch digest contract mismatch",
        ));
    }
    if let Some(existing) = v2_receipts::receipt_for_request(transaction, &batch.request_id)? {
        if existing.source_id == batch.source_id && existing.batch_digest == digest {
            let sequence =
                v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?
                    .ok_or(AdmissionError::CorruptState("receipt has no history batch"))?;
            return Ok(AdmissionOutcome::Replay { sequence });
        }
        return Err(AdmissionError::RequestConflict);
    }
    if v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?.is_some() {
        return Err(AdmissionError::CorruptState(
            "history batch exists without receipt",
        ));
    }
    let current_cursor: Option<String> = transaction
        .query_row(
            "SELECT cursor FROM agenturm_source_state WHERE source_id = ?1",
            [&batch.source_id],
            |row| row.get(0),
        )
        .optional()?;
    if current_cursor != batch.expected_cursor {
        return Err(AdmissionError::StaleCursor);
    }
    let retention = read_retention_state(transaction)?;
    let admitted_at = batch_admission_time();
    let existing_source_key =
        v2_identity::lookup_source(transaction, &batch.source_id).map_err(map_identity)?;
    let mut prepared = Vec::with_capacity(batch.observations.len());
    for observation in &batch.observations {
        let event_digest = v2_receipts::event_digest(&batch.source_id, observation)?;
        let kind_json = serde_json::to_string(&observation.kind)?;
        let encoded = v2_kind::encode_kind_json(&kind_json)?;
        if encoded.payload_json != kind_json {
            return Err(AdmissionError::CorruptState(
                "observation kind payload changed during validation",
            ));
        }
        let timestamp = i64::try_from(observation.observed_at_unix_ns)
            .map_err(|_| AdmissionError::Invalid("timestamp exceeds SQLite INTEGER"))?;
        let duplicate = match prior_event_digest(
            transaction,
            existing_source_key,
            &batch.source_id,
            &observation.event_id,
            observation.revision,
        )? {
            Some(prior) => {
                if prior == event_digest {
                    true
                } else {
                    return Err(AdmissionError::EventConflict {
                        event_id: observation.event_id.clone(),
                    });
                }
            }
            None => false,
        };
        let retained = !duplicate
            && observation_age_time(observation, timestamp, admitted_at)
                >= retention.cutoff_unix_ns;
        prepared.push(PreparedObservation {
            observation,
            event_digest,
            kind_json,
            kind_code: encoded.kind_code,
            state_code: encoded.state_code,
            timestamp,
            retained,
            duplicate,
        });
    }

    let event_count = i64::try_from(batch.observations.len())
        .map_err(|_| AdmissionError::Invalid("event count exceeds SQLite INTEGER"))?;
    let receipt = ReceiptRecord::new(
        batch.request_id.clone(),
        batch.source_id.clone(),
        digest,
        event_count,
    )?;
    if v2_receipts::record_receipt(transaction, &receipt)? == RecordOutcome::Replay {
        let sequence = v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?
            .ok_or(AdmissionError::CorruptState("receipt has no history batch"))?;
        return Ok(AdmissionOutcome::Replay { sequence });
    }
    let sequence = allocate_history_sequence(transaction)?;
    v2_receipts::record_history_batch_with_sequence(
        transaction,
        &batch.request_id,
        sequence,
        admitted_at,
    )?;

    let mut source_key = existing_source_key;
    let mut inserted = 0usize;
    let mut deltas = BTreeMap::<String, SessionDelta>::new();
    let mut request_events = Vec::new();
    for prepared_observation in &prepared {
        if prepared_observation.duplicate {
            continue;
        }
        let observation = prepared_observation.observation;
        if needs_request_index(observation) {
            request_events.push(observation.event_id.clone());
        }
        if !prepared_observation.retained {
            v2_receipts::record_retired_observation(
                transaction,
                &batch.source_id,
                &observation.event_id,
                observation.revision,
                prepared_observation.event_digest,
            )?;
            continue;
        }
        if source_key.is_none() {
            source_key = Some(
                v2_identity::intern_source(transaction, &batch.source_id).map_err(map_identity)?,
            );
        }
        let source_key = source_key.expect("source key was interned");
        let (session_key_value, session_id) = match observation.identity.scope {
            StoredScope::Session => {
                let session_id = observation.identity.session_id.as_deref().ok_or(
                    AdmissionError::CorruptState("session scope requires a session ID"),
                )?;
                let session_key = v2_identity::intern_session(transaction, source_key, session_id)
                    .map_err(map_identity)?;
                (Some(session_key.sql_value()), Some(session_id))
            }
            StoredScope::Source => (None, None),
        };
        let scope = match observation.identity.scope {
            StoredScope::Source => "source",
            StoredScope::Session => "session",
        };
        transaction.execute(
            "INSERT INTO agenturm_observations
                (source_key, event_id, revision, history_sequence, event_digest,
                 scope, session_key, worker_id, turn_id, operation_id,
                 observed_at_unix_ns, kind_json, kind_code, state_code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                source_key.sql_value(),
                observation.event_id,
                i64::from(observation.revision),
                sequence.get(),
                prepared_observation.event_digest,
                scope,
                session_key_value,
                observation.identity.worker_id,
                observation.identity.turn_id,
                observation.identity.operation_id,
                prepared_observation.timestamp,
                prepared_observation.kind_json,
                prepared_observation.kind_code,
                prepared_observation.state_code,
            ],
        )?;
        if let Some(session_id) = session_id {
            let delta = deltas.entry(session_id.to_owned()).or_default();
            delta.count += 1;
            delta.timestamp = delta.timestamp.max(prepared_observation.timestamp);
        }
        inserted += 1;
    }

    if batch.observations.iter().any(needs_content_proof) {
        record_content_cursor_proof(transaction, &batch.request_id, &batch.next_cursor)?;
    }
    for (session_id, delta) in &deltas {
        transaction.execute(
            "INSERT INTO agenturm_session_summaries
                (source_id, session_id, last_activity_unix_ns, observation_count,
                 latest_sequence)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(source_id, session_id) DO UPDATE SET
                last_activity_unix_ns = max(
                    last_activity_unix_ns, excluded.last_activity_unix_ns
                ),
                observation_count = observation_count + excluded.observation_count,
                latest_sequence = max(latest_sequence, excluded.latest_sequence)",
            params![
                batch.source_id,
                session_id,
                delta.timestamp,
                delta.count,
                sequence.get()
            ],
        )?;
    }
    if !request_events.is_empty()
        && let Some(source_key) = source_key
    {
        for session_id in affected_request_sessions(transaction, source_key, &request_events)? {
            rebuild_request_index_session(
                transaction,
                source_key,
                &batch.source_id,
                &session_id,
                sequence.get(),
            )?;
        }
    }
    if let Some(prior) = current_cursor.as_deref()
        && let Some((family, _)) = prior.split_once(':')
        && family.len() <= 16
        && family.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && batch
            .next_cursor
            .split_once(':')
            .is_some_and(|(next, _)| next != family)
    {
        transaction.execute(
            "INSERT OR IGNORE INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
            params![
                format!("retired_source_checkpoint:{family}:{}", batch.source_id),
                prior
            ],
        )?;
    }
    transaction.execute(
        "INSERT INTO agenturm_source_state (source_id, cursor) VALUES (?1, ?2)
         ON CONFLICT(source_id) DO UPDATE SET cursor = excluded.cursor",
        params![batch.source_id, batch.next_cursor],
    )?;
    Ok(AdmissionOutcome::Committed { sequence, inserted })
}

/// Atomically admits one compact batch in an Immediate writer transaction.
pub fn admit_compact_batch(
    connection: &mut Connection,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_with_hooks(connection, batch, |_| Ok(()), |_| Ok(()))
}

pub(crate) fn admit_compact_batch_with_hooks<B, A>(
    connection: &mut Connection,
    batch: &ObservationBatch,
    before_commit: B,
    after_commit: A,
) -> Result<AdmissionOutcome, AdmissionError>
where
    B: FnOnce(&Connection) -> Result<(), AdmissionError>,
    A: FnOnce(&Connection) -> Result<(), AdmissionError>,
{
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = admit_compact_batch_in(&transaction, batch)?;
    before_commit(&transaction)?;
    transaction.commit()?;
    after_commit(connection)?;
    Ok(outcome)
}

struct RawCompactObservation {
    source_key: i64,
    session_key: Option<i64>,
    source_bytes: Vec<u8>,
    session_bytes: Option<Vec<u8>>,
    event_id: String,
    revision: i64,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
}

/// Bounded reverse-mapped read boundary mirroring the store's external
/// chronological observation order. External source/session strings and absent
/// session/worker semantics come only from the identity dictionaries.
pub fn read_observations_at_snapshot(
    connection: &Connection,
    snapshot: Option<ReadSnapshot>,
    limit: usize,
) -> Result<(ReadSnapshot, Vec<(String, StoredObservation)>), AdmissionError> {
    if limit == 0 || limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(AdmissionError::Invalid("observation page limit is invalid"));
    }
    let (resolved, watermark) = resolve_compact_snapshot(connection, snapshot)?;
    let limit = i64::try_from(limit)
        .map_err(|_| AdmissionError::Invalid("observation page limit is invalid"))?;
    let mut statement = connection.prepare(
        "SELECT o.source_key, o.session_key, s.source_id, ss.session_id,
                o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                o.operation_id, o.observed_at_unix_ns, o.kind_json,
                o.kind_code, o.state_code
         FROM agenturm_observations AS o
         JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE h.sequence <= ?1
         ORDER BY o.observed_at_unix_ns ASC, s.source_id ASC,
                  o.event_id ASC, o.revision ASC
         LIMIT ?2",
    )?;
    let raw = statement
        .query_map(params![watermark, limit], |row| {
            Ok(RawCompactObservation {
                source_key: row.get(0)?,
                session_key: row.get(1)?,
                source_bytes: row.get(2)?,
                session_bytes: row.get(3)?,
                event_id: row.get(4)?,
                revision: row.get(5)?,
                scope: row.get(6)?,
                worker_id: row.get(7)?,
                turn_id: row.get(8)?,
                operation_id: row.get(9)?,
                observed_at: row.get(10)?,
                kind_json: row.get(11)?,
                kind_code: row.get(12)?,
                state_code: row.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut rows = Vec::with_capacity(raw.len());
    for row in raw {
        let (source_key, source_id) =
            decode_source_identity(connection, row.source_key, row.source_bytes)?;
        let session_id =
            decode_session_identity(connection, source_key, row.session_key, row.session_bytes)?;
        let scope = match row.scope.as_str() {
            "source" => StoredScope::Source,
            "session" => StoredScope::Session,
            _ => return Err(AdmissionError::CorruptState("unknown observation scope")),
        };
        if (scope == StoredScope::Session) != session_id.is_some() {
            return Err(AdmissionError::CorruptState(
                "stored observation scope does not match session identity",
            ));
        }
        let revision = u32::try_from(row.revision)
            .map_err(|_| AdmissionError::CorruptState("stored revision is invalid"))?;
        let observed_at = u64::try_from(row.observed_at)
            .map_err(|_| AdmissionError::CorruptState("stored timestamp is invalid"))?;
        let _ = v2_kind::decode_kind_fields(row.kind_code, row.state_code, &row.kind_json)?;
        let kind: ObservationKind = serde_json::from_str(&row.kind_json)?;
        rows.push((
            source_id,
            StoredObservation {
                event_id: row.event_id,
                revision,
                identity: ObservationIdentity {
                    scope,
                    session_id,
                    worker_id: row.worker_id,
                    turn_id: row.turn_id,
                    operation_id: row.operation_id,
                },
                observed_at_unix_ns: observed_at,
                kind,
            },
        ));
    }
    Ok((resolved, rows))
}

/// Compact observation equivalent of the C03 external request lookup.
pub fn compact_observation_reference(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<ObservationReference>, AdmissionError> {
    let Some(source_key) =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity)?
    else {
        return Ok(None);
    };
    let sequence: Option<HistorySequence> = connection
        .query_row(
            "SELECT history_sequence FROM agenturm_observations
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_key.sql_value(), event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sequence) = sequence else {
        return Ok(None);
    };
    let request_id = v2_receipts::request_id_for_sequence(connection, sequence)?.ok_or(
        AdmissionError::CorruptState("observation references a missing history batch"),
    )?;
    Ok(Some(ObservationReference {
        history_sequence: sequence,
        request_id,
    }))
}

/// Reads a compact observation's exact 32-byte digest by external identity.
pub fn compact_observation_digest(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<Sha256Digest>, AdmissionError> {
    let Some(source_key) =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity)?
    else {
        return Ok(None);
    };
    Ok(connection
        .query_row(
            "SELECT event_digest FROM agenturm_observations
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_key.sql_value(), event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?)
}

/// Reads a source's external opaque cursor (checkpoint) for API parity.
pub fn compact_source_cursor(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<String>, AdmissionError> {
    v2_identity::validate_source_id(source_id).map_err(map_identity)?;
    Ok(connection
        .query_row(
            "SELECT cursor FROM agenturm_source_state WHERE source_id = ?1",
            [source_id],
            |row| row.get(0),
        )
        .optional()?)
}
