//! Exact v4 observation-to-evidence locators.
//!
//! The caller owns schema composition, authorization, and transaction
//! boundaries. State changes never create or commit a transaction. The digest
//! and per-source manifest are consistency metadata, not authenticators.
//!
//! This module checks locator-to-block metadata but does not duplicate D02
//! frame/header/checksum validation. Before any archive payload is decompressed,
//! the caller must use
//! `evidence_blocks::read_evidence_block_by_id_in(tx, expected_owner, block_id)`.
//! The helper is available from the D02 module and is used by the exact v4
//! candidate reader.

#![allow(dead_code)]

use agenturm_sqlite_metrics::StatementVmBudget;
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::fmt::{self, Display, Formatter};

const LOCATOR_TABLE: &str = "agenturm_v4_observation_locators";
const SEQUENCE_INDEX: &str = "agenturm_v4_observation_locators_by_sequence";
const MANIFEST_TABLE: &str = "agenturm_v4_locator_manifest";
const MAX_EVENT_ID_BYTES: usize = 256;
const MAX_IDENTITY_ID_BYTES: usize = 512;
const MAX_SESSION_ID_BYTES: usize = 512;
const MAX_ACCESS_DOMAIN_BYTES: usize = 128;
const MAX_RECORD_ORDINAL: i64 = 127;
const MAX_BLOCK_RECORDS: i64 = 128;
const MAX_REVISION: i64 = u32::MAX as i64;

/// Exact v4 DDL owned by this module. The v4 schema composer must install it
/// after the source-key, history-batch, and evidence-block tables.
pub(crate) const SCHEMA_FRAGMENT: &str = r#"CREATE TABLE agenturm_v4_observation_locators (
    source_key INTEGER NOT NULL CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES agenturm_v2_source_keys(source_key),
    session_id TEXT
        CHECK(session_id IS NULL OR
              length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    history_sequence INTEGER NOT NULL
        CHECK(typeof(history_sequence) = 'integer' AND history_sequence > 0)
        REFERENCES agenturm_history_batches(sequence),
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    operation_id TEXT
        CHECK(operation_id IS NULL OR
              length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512),
    observed_at_unix_ns INTEGER NOT NULL
        CHECK(typeof(observed_at_unix_ns) = 'integer' AND observed_at_unix_ns >= 0),
    worker_id TEXT
        CHECK(worker_id IS NULL OR
              length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512),
    turn_id TEXT
        CHECK(turn_id IS NULL OR
              length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512),
    state TEXT NOT NULL COLLATE BINARY CHECK(state IN ('hot', 'archive', 'retired')),
    block_id INTEGER CHECK(block_id IS NULL OR block_id > 0)
        REFERENCES agenturm_evidence_blocks(block_id),
    record_ordinal INTEGER
        CHECK(record_ordinal IS NULL OR record_ordinal BETWEEN 0 AND 127),
    record_digest BLOB
        CHECK(record_digest IS NULL OR
              (typeof(record_digest) = 'blob' AND length(record_digest) = 32)),
    PRIMARY KEY(source_key, event_id, revision),
    UNIQUE(block_id, record_ordinal),
    CHECK(
        (state = 'archive'
            AND block_id IS NOT NULL
            AND record_ordinal IS NOT NULL
            AND record_digest IS NOT NULL
            AND typeof(record_digest) = 'blob'
            AND length(record_digest) = 32)
        OR
        (state IN ('hot', 'retired')
            AND block_id IS NULL
            AND record_ordinal IS NULL
            AND record_digest IS NULL)
    )
) WITHOUT ROWID;

CREATE INDEX agenturm_v4_observation_locators_by_sequence
    ON agenturm_v4_observation_locators
       (source_key, history_sequence, event_id, revision);

CREATE TABLE agenturm_v4_locator_manifest (
    source_key INTEGER PRIMARY KEY NOT NULL
        CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES agenturm_v2_source_keys(source_key),
    locator_count INTEGER NOT NULL
        CHECK(typeof(locator_count) = 'integer' AND locator_count > 0)
) WITHOUT ROWID;
"#;

const LOCATOR_TABLE_SQL: &str = "CREATE TABLE agenturm_v4_observation_locators (
    source_key INTEGER NOT NULL CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES agenturm_v2_source_keys(source_key),
    session_id TEXT
        CHECK(session_id IS NULL OR
              length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    history_sequence INTEGER NOT NULL
        CHECK(typeof(history_sequence) = 'integer' AND history_sequence > 0)
        REFERENCES agenturm_history_batches(sequence),
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    operation_id TEXT
        CHECK(operation_id IS NULL OR
              length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512),
    observed_at_unix_ns INTEGER NOT NULL
        CHECK(typeof(observed_at_unix_ns) = 'integer' AND observed_at_unix_ns >= 0),
    worker_id TEXT
        CHECK(worker_id IS NULL OR
              length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512),
    turn_id TEXT
        CHECK(turn_id IS NULL OR
              length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512),
    state TEXT NOT NULL COLLATE BINARY CHECK(state IN ('hot', 'archive', 'retired')),
    block_id INTEGER CHECK(block_id IS NULL OR block_id > 0)
        REFERENCES agenturm_evidence_blocks(block_id),
    record_ordinal INTEGER
        CHECK(record_ordinal IS NULL OR record_ordinal BETWEEN 0 AND 127),
    record_digest BLOB
        CHECK(record_digest IS NULL OR
              (typeof(record_digest) = 'blob' AND length(record_digest) = 32)),
    PRIMARY KEY(source_key, event_id, revision),
    UNIQUE(block_id, record_ordinal),
    CHECK(
        (state = 'archive'
            AND block_id IS NOT NULL
            AND record_ordinal IS NOT NULL
            AND record_digest IS NOT NULL
            AND typeof(record_digest) = 'blob'
            AND length(record_digest) = 32)
        OR
        (state IN ('hot', 'retired')
            AND block_id IS NULL
            AND record_ordinal IS NULL
            AND record_digest IS NULL)
    )
) WITHOUT ROWID";

const SEQUENCE_INDEX_SQL: &str = "CREATE INDEX agenturm_v4_observation_locators_by_sequence
    ON agenturm_v4_observation_locators
       (source_key, history_sequence, event_id, revision)";

const MANIFEST_TABLE_SQL: &str = "CREATE TABLE agenturm_v4_locator_manifest (
    source_key INTEGER PRIMARY KEY NOT NULL
        CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES agenturm_v2_source_keys(source_key),
    locator_count INTEGER NOT NULL
        CHECK(typeof(locator_count) = 'integer' AND locator_count > 0)
) WITHOUT ROWID";

const SCHEMA_OBJECTS: [(&str, &str, &str); 3] = [
    ("index", SEQUENCE_INDEX, SEQUENCE_INDEX_SQL),
    ("table", MANIFEST_TABLE, MANIFEST_TABLE_SQL),
    ("table", LOCATOR_TABLE, LOCATOR_TABLE_SQL),
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LocatorState {
    Hot,
    Archive {
        block_id: i64,
        record_ordinal: u8,
        record_digest: [u8; 32],
    },
    Retired,
}

/// One logical revision. Sequence, admission digest, session, operation,
/// timestamp, worker, and turn fields are immutable across state changes; the
/// manifest counts this logical row once. The admission `event_digest` is
/// distinct from archive `record_digest`, which is SHA-256 over exact encoded
/// envelope bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservationLocator {
    pub(crate) source_key: i64,
    pub(crate) session_id: Option<String>,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) history_sequence: u64,
    pub(crate) event_digest: [u8; 32],
    /// Optional envelope operation identity, retained in every locator state.
    pub(crate) operation_id: Option<String>,
    /// Envelope observation timestamp in Unix nanoseconds.
    pub(crate) observed_at_unix_ns: u64,
    /// Exact worker scope, checked before an archived block can be decoded.
    pub(crate) worker_id: Option<String>,
    /// Exact turn scope, checked before an archived block can be decoded.
    pub(crate) turn_id: Option<String>,
    pub(crate) state: LocatorState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LocatorWriteOutcome {
    Inserted,
    Replay,
}

#[derive(Debug)]
pub(crate) enum EvidenceLocatorError {
    InvalidInput(&'static str),
    SchemaMismatch,
    LocatorConflict,
    MissingLocator,
    InvalidTransition,
    ScopeMismatch,
    CorruptState(&'static str),
    StatementBudgetExceeded,
    Sqlite(rusqlite::Error),
}

impl Display for EvidenceLocatorError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => {
                write!(formatter, "invalid observation locator input: {message}")
            }
            Self::SchemaMismatch => formatter.write_str("v4 observation locator schema is invalid"),
            Self::LocatorConflict => {
                formatter.write_str("observation locator conflicts with an existing revision")
            }
            Self::MissingLocator => {
                formatter.write_str("observation locator revision does not exist")
            }
            Self::InvalidTransition => {
                formatter.write_str("observation locator state transition is not permitted")
            }
            Self::ScopeMismatch => formatter
                .write_str("observation locator session, worker, or turn scope does not match"),
            Self::CorruptState(message) => {
                write!(formatter, "corrupt v4 observation locator state: {message}")
            }
            Self::StatementBudgetExceeded => {
                formatter.write_str("observation locator read exceeded its statement VM budget")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for EvidenceLocatorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for EvidenceLocatorError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

fn stop_if_statement_budget_exceeded(
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<(), EvidenceLocatorError> {
    if budget.is_some_and(|budget| budget.exceeded()) {
        Err(EvidenceLocatorError::StatementBudgetExceeded)
    } else {
        Ok(())
    }
}

/// Validates the exact three named v4 objects owned by this module. The
/// containing store separately validates the complete v4 inventory.
pub(crate) fn validate_schema(
    connection: &rusqlite::Connection,
) -> Result<(), EvidenceLocatorError> {
    let mut statement = connection.prepare(
        "SELECT type, name, sql FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite_%'
           AND (name IN (?1, ?2, ?3)
                OR tbl_name IN (?1, ?2, ?3))
         ORDER BY type, name
         LIMIT 4",
    )?;
    let objects = statement
        .query_map(
            params![LOCATOR_TABLE, SEQUENCE_INDEX, MANIFEST_TABLE],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let expected = SCHEMA_OBJECTS
        .iter()
        .map(|(kind, name, sql)| ((*kind).to_owned(), (*name).to_owned(), (*sql).to_owned()))
        .collect::<Vec<_>>();
    if objects != expected {
        return Err(EvidenceLocatorError::SchemaMismatch);
    }
    Ok(())
}

/// Validates the exact V4 locator objects or the exact V5 combined locator
/// contract. Shared admission, archive and shared archive-slot verification
/// helpers use this dispatch so both established formats remain operational
/// without weakening either strict schema validator. Format-specific integrity
/// entrypoints remain strict.
fn validate_schema_v4_or_v5(connection: &rusqlite::Connection) -> Result<(), EvidenceLocatorError> {
    match validate_schema_v5(connection) {
        Ok(()) => Ok(()),
        Err(EvidenceLocatorError::SchemaMismatch) => validate_schema(connection),
        Err(error) => Err(error),
    }
}

/// Validates the exact V4 locator objects plus the V5 owner-time index. The
/// V4 validator above intentionally remains strict and rejects this extension.
pub(crate) fn validate_schema_v5(
    connection: &rusqlite::Connection,
) -> Result<(), EvidenceLocatorError> {
    let mut statement = connection.prepare(
        "SELECT type, name, sql FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite_%'
           AND (name IN (?1, ?2, ?3, ?4)
                OR tbl_name IN (?1, ?2, ?3, ?4))
         ORDER BY type, name
         LIMIT 5",
    )?;
    let objects = statement
        .query_map(
            params![
                LOCATOR_TABLE,
                SEQUENCE_INDEX,
                MANIFEST_TABLE,
                crate::v5_locator_index::INDEX_NAME
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut expected = SCHEMA_OBJECTS
        .iter()
        .map(|(kind, name, sql)| ((*kind).to_owned(), (*name).to_owned(), (*sql).to_owned()))
        .collect::<Vec<_>>();
    expected.push((
        "index".to_owned(),
        crate::v5_locator_index::INDEX_NAME.to_owned(),
        crate::v5_locator_index::INDEX_SQL.to_owned(),
    ));
    expected.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    if objects != expected {
        return Err(EvidenceLocatorError::SchemaMismatch);
    }
    Ok(())
}

/// Inserts a hot or retired logical revision in the caller's transaction. Use
/// [`insert_archived_locator_in`] when an exact encoded envelope is available.
/// An identical retry is a no-op; an existing key with different immutable
/// metadata or state conflicts. Only a genuinely new key increments the source
/// manifest.
pub(crate) fn insert_locator_in(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
) -> Result<LocatorWriteOutcome, EvidenceLocatorError> {
    if matches!(&locator.state, LocatorState::Archive { .. }) {
        return Err(EvidenceLocatorError::InvalidInput(
            "use insert_archived_locator_in with exact envelope bytes",
        ));
    }
    insert_locator_record_in(transaction, locator)
}

/// Inserts a new archived logical revision, deriving `record_digest` from the
/// exact encoded envelope bytes rather than from the admission `event_digest`.
/// `locator` supplies immutable observation metadata; its state must be hot or
/// retired and is replaced by the archive target.
pub(crate) fn insert_archived_locator_in(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    block_id: i64,
    record_ordinal: u8,
    exact_encoded_envelope_bytes: &[u8],
) -> Result<LocatorWriteOutcome, EvidenceLocatorError> {
    if matches!(&locator.state, LocatorState::Archive { .. }) {
        return Err(EvidenceLocatorError::InvalidInput(
            "archived insert requires a non-archive locator template",
        ));
    }
    let mut archived = locator.clone();
    archived.state = LocatorState::Archive {
        block_id,
        record_ordinal,
        record_digest: record_digest_for_envelope(exact_encoded_envelope_bytes),
    };
    insert_locator_record_in(transaction, &archived)
}

fn insert_locator_record_in(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
) -> Result<LocatorWriteOutcome, EvidenceLocatorError> {
    validate_schema_v4_or_v5(transaction)?;
    validate_locator(locator)?;
    validate_source_and_sequence(
        transaction,
        locator.source_key,
        i64::try_from(locator.history_sequence)
            .map_err(|_| EvidenceLocatorError::InvalidInput("history sequence"))?,
    )
    .map_err(|error| match error {
        EvidenceLocatorError::CorruptState("locator source or history batch is missing") => {
            EvidenceLocatorError::InvalidInput("source key or history sequence")
        }
        other => other,
    })?;
    validate_state_target(
        transaction,
        locator.source_key,
        locator.session_id.as_deref(),
        &locator.state,
    )?;

    if let Some(existing) = read_locator_exact_in(
        transaction,
        locator.source_key,
        &locator.event_id,
        locator.revision,
        None,
    )? {
        return if existing == *locator {
            Ok(LocatorWriteOutcome::Replay)
        } else {
            Err(EvidenceLocatorError::LocatorConflict)
        };
    }

    validate_manifest_before_insert(transaction, locator.source_key)?;
    let (state, block_id, record_ordinal, record_digest) = state_columns(&locator.state);
    transaction.execute(
        "INSERT INTO agenturm_v4_observation_locators
             (source_key, session_id, event_id, revision, history_sequence,
              event_digest, operation_id, observed_at_unix_ns, worker_id, turn_id,
              state, block_id, record_ordinal, record_digest)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            locator.source_key,
            locator.session_id,
            locator.event_id,
            i64::from(locator.revision),
            i64::try_from(locator.history_sequence).map_err(|_| {
                EvidenceLocatorError::InvalidInput("history sequence exceeds SQLite range")
            })?,
            locator.event_digest.as_slice(),
            locator.operation_id,
            i64::try_from(locator.observed_at_unix_ns).map_err(|_| {
                EvidenceLocatorError::InvalidInput("observed timestamp exceeds SQLite range")
            })?,
            locator.worker_id,
            locator.turn_id,
            state,
            block_id,
            record_ordinal,
            record_digest.as_ref().map(|digest| digest.as_slice()),
        ],
    )?;
    increment_manifest_in(transaction, locator.source_key)?;
    Ok(LocatorWriteOutcome::Inserted)
}

/// Changes only to hot or retired state for an existing logical revision.
/// Use [`set_locator_archive_in`] to archive, so the record digest is derived
/// from exact encoded envelope bytes. The original observation metadata stays
/// unchanged and the manifest is unchanged. The caller must roll back its
/// transaction if an error is returned after any other writes in that
/// transaction. The only non-replay transition is hot→retired; hot→archive is
/// handled by the archive-specific helper, and archived rows remain immutable
/// so block/slot coverage stays one-to-one.
pub(crate) fn set_locator_state_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    revision: u32,
    expected_history_sequence: u64,
    expected_event_digest: [u8; 32],
    new_state: LocatorState,
) -> Result<bool, EvidenceLocatorError> {
    if matches!(&new_state, LocatorState::Archive { .. }) {
        return Err(EvidenceLocatorError::InvalidInput(
            "use set_locator_archive_in with exact envelope bytes",
        ));
    }
    set_locator_state_record_in(
        transaction,
        source_key,
        event_id,
        revision,
        expected_history_sequence,
        expected_event_digest,
        new_state,
    )
}

/// Transitions one existing revision to archive state, hashing the exact
/// encoded envelope bytes with SHA-256 for `record_digest`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_locator_archive_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    revision: u32,
    expected_history_sequence: u64,
    expected_event_digest: [u8; 32],
    block_id: i64,
    record_ordinal: u8,
    exact_encoded_envelope_bytes: &[u8],
) -> Result<bool, EvidenceLocatorError> {
    set_locator_state_record_in(
        transaction,
        source_key,
        event_id,
        revision,
        expected_history_sequence,
        expected_event_digest,
        LocatorState::Archive {
            block_id,
            record_ordinal,
            record_digest: record_digest_for_envelope(exact_encoded_envelope_bytes),
        },
    )
}

fn set_locator_state_record_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    revision: u32,
    expected_history_sequence: u64,
    expected_event_digest: [u8; 32],
    new_state: LocatorState,
) -> Result<bool, EvidenceLocatorError> {
    validate_schema_v4_or_v5(transaction)?;
    validate_identity(source_key, event_id)?;
    if expected_history_sequence == 0 || i64::try_from(expected_history_sequence).is_err() {
        return Err(EvidenceLocatorError::InvalidInput("history sequence"));
    }
    let Some(existing) = read_locator_exact_in(transaction, source_key, event_id, revision, None)?
    else {
        return Err(EvidenceLocatorError::MissingLocator);
    };
    if existing.history_sequence != expected_history_sequence
        || existing.event_digest != expected_event_digest
    {
        return Err(EvidenceLocatorError::LocatorConflict);
    }
    if existing.state == new_state {
        validate_state_target(
            transaction,
            source_key,
            existing.session_id.as_deref(),
            &new_state,
        )?;
        return Ok(false);
    }
    if !is_allowed_transition(&existing.state, &new_state) {
        return Err(EvidenceLocatorError::InvalidTransition);
    }
    validate_state_target(
        transaction,
        source_key,
        existing.session_id.as_deref(),
        &new_state,
    )?;

    let (state, block_id, record_ordinal, record_digest) = state_columns(&new_state);
    let updated = transaction.execute(
        "UPDATE agenturm_v4_observation_locators
         SET state = ?4, block_id = ?5, record_ordinal = ?6, record_digest = ?7
         WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
           AND history_sequence = ?8 AND event_digest = ?9",
        params![
            source_key,
            event_id,
            i64::from(revision),
            state,
            block_id,
            record_ordinal,
            record_digest.as_ref().map(|digest| digest.as_slice()),
            i64::try_from(expected_history_sequence).map_err(|_| {
                EvidenceLocatorError::InvalidInput("history sequence exceeds SQLite range")
            })?,
            expected_event_digest.as_slice(),
        ],
    )?;
    if updated != 1 {
        return Err(EvidenceLocatorError::CorruptState(
            "locator changed inside the caller transaction",
        ));
    }
    Ok(true)
}

fn is_allowed_transition(from: &LocatorState, to: &LocatorState) -> bool {
    matches!(
        (from, to),
        (
            LocatorState::Hot,
            LocatorState::Archive { .. } | LocatorState::Retired
        )
    )
}

/// Performs an exact-key lookup, optionally fenced by a snapshot sequence, and
/// checks the requested worker/turn against the locator before returning an
/// archived target. The helper does not decompress blocks. The caller must
/// still call [`verify_envelope_metadata`] after decoding the envelope.
/// There is no range, neighboring-slot, or digest-based fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lookup_locator_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    requested_session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    snapshot_sequence: Option<u64>,
    requested_worker_id: Option<&str>,
    requested_turn_id: Option<&str>,
) -> Result<Option<ObservationLocator>, EvidenceLocatorError> {
    lookup_locator_with_schema(
        transaction,
        source_key,
        requested_session_id,
        event_id,
        revision,
        snapshot_sequence,
        requested_worker_id,
        requested_turn_id,
        validate_schema_v4_or_v5,
        None,
    )
}

/// Exact lookup for the composed V5 contract. It differs only in permitting
/// the V5 owner-time index beside the otherwise byte-identical V4 locator set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lookup_locator_v5_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    requested_session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    snapshot_sequence: Option<u64>,
    requested_worker_id: Option<&str>,
    requested_turn_id: Option<&str>,
    budget: StatementVmBudget<'_, '_>,
) -> Result<Option<ObservationLocator>, EvidenceLocatorError> {
    lookup_locator_with_schema(
        transaction,
        source_key,
        requested_session_id,
        event_id,
        revision,
        snapshot_sequence,
        requested_worker_id,
        requested_turn_id,
        validate_schema_v5,
        Some(budget),
    )
}

#[allow(clippy::too_many_arguments)]
fn lookup_locator_with_schema(
    transaction: &Transaction<'_>,
    source_key: i64,
    requested_session_id: Option<&str>,
    event_id: &str,
    revision: u32,
    snapshot_sequence: Option<u64>,
    requested_worker_id: Option<&str>,
    requested_turn_id: Option<&str>,
    validate: fn(&rusqlite::Connection) -> Result<(), EvidenceLocatorError>,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<Option<ObservationLocator>, EvidenceLocatorError> {
    validate(transaction)?;
    stop_if_statement_budget_exceeded(budget)?;
    validate_identity(source_key, event_id)?;
    validate_requested_scope(requested_session_id, requested_worker_id, requested_turn_id)?;
    let snapshot_sequence = snapshot_sequence
        .map(|sequence| {
            i64::try_from(sequence).map_err(|_| {
                EvidenceLocatorError::InvalidInput("snapshot sequence exceeds SQLite range")
            })
        })
        .transpose()?;
    ensure_unique_exact_revision(
        transaction,
        source_key,
        event_id,
        revision,
        snapshot_sequence,
    )?;
    stop_if_statement_budget_exceeded(budget)?;
    let row = transaction
        .query_row(
            "SELECT
                 CASE WHEN typeof(source_key) = 'integer' AND source_key > 0
                      THEN source_key ELSE 0 END,
                 CASE WHEN typeof(event_id) = 'text'
                            AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                      THEN event_id ELSE '' END,
                 CASE WHEN typeof(revision) = 'integer'
                            AND revision BETWEEN 0 AND 4294967295
                      THEN revision ELSE -1 END,
                 CASE WHEN typeof(history_sequence) = 'integer' AND history_sequence > 0
                      THEN history_sequence ELSE 0 END,
                 CASE WHEN typeof(event_digest) = 'blob' AND length(event_digest) = 32
                      THEN event_digest END,
                 CASE WHEN session_id IS NULL THEN NULL
                      WHEN typeof(session_id) = 'text'
                           AND length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
                      THEN session_id END,
                 CASE WHEN operation_id IS NULL THEN NULL
                      WHEN typeof(operation_id) = 'text'
                           AND length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512
                      THEN operation_id END,
                 CASE WHEN typeof(observed_at_unix_ns) = 'integer'
                            AND observed_at_unix_ns >= 0
                      THEN observed_at_unix_ns ELSE -1 END,
                 CASE WHEN worker_id IS NULL THEN NULL
                      WHEN typeof(worker_id) = 'text'
                           AND length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512
                      THEN worker_id END,
                 CASE WHEN turn_id IS NULL THEN NULL
                      WHEN typeof(turn_id) = 'text'
                           AND length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512
                      THEN turn_id END,
                 CASE WHEN state IN ('hot', 'archive', 'retired') THEN state ELSE '' END,
                 CASE WHEN typeof(block_id) = 'integer' AND block_id > 0
                      THEN block_id END,
                 CASE WHEN typeof(record_ordinal) = 'integer'
                            AND record_ordinal BETWEEN 0 AND 127
                      THEN record_ordinal END,
                 CASE WHEN typeof(record_digest) = 'blob' AND length(record_digest) = 32
                      THEN record_digest END,
                 block_id IS NULL, record_ordinal IS NULL, record_digest IS NULL,
                 session_id IS NULL, operation_id IS NULL,
                 worker_id IS NULL, turn_id IS NULL
             FROM agenturm_v4_observation_locators
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
               AND (?4 IS NULL OR history_sequence <= ?4)
             LIMIT 1",
            params![source_key, event_id, i64::from(revision), snapshot_sequence],
            raw_locator_from_row,
        )
        .optional()?;
    stop_if_statement_budget_exceeded(budget)?;
    let locator = row
        .map(|raw| decode_locator(transaction, raw, budget))
        .transpose()?;
    if let Some(locator) = &locator {
        verify_requested_scope(
            locator,
            requested_session_id,
            requested_worker_id,
            requested_turn_id,
        )?;
    }
    Ok(locator)
}

/// Selects the greatest numeric event revision visible at `snapshot_sequence`.
/// `history_sequence <= snapshot_sequence` determines eligibility only; batch
/// sequence is not a revision-ordering key. Duplicate eligible logical
/// revisions are corruption, not an ordering tie to resolve. The result may be
/// hot, archived, or retired; callers must not substitute a neighboring
/// revision when a retired winner is returned.
pub(crate) fn latest_locator_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    requested_session_id: Option<&str>,
    event_id: &str,
    snapshot_sequence: u64,
    requested_worker_id: Option<&str>,
    requested_turn_id: Option<&str>,
) -> Result<Option<ObservationLocator>, EvidenceLocatorError> {
    validate_schema_v4_or_v5(transaction)?;
    validate_identity(source_key, event_id)?;
    validate_requested_scope(requested_session_id, requested_worker_id, requested_turn_id)?;
    let snapshot_sequence = i64::try_from(snapshot_sequence).map_err(|_| {
        EvidenceLocatorError::InvalidInput("snapshot sequence exceeds SQLite range")
    })?;
    ensure_no_duplicate_eligible_revisions(transaction, source_key, event_id, snapshot_sequence)?;
    let row = transaction
        .query_row(
            "SELECT
                 CASE WHEN typeof(source_key) = 'integer' AND source_key > 0
                      THEN source_key ELSE 0 END,
                 CASE WHEN typeof(event_id) = 'text'
                            AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                      THEN event_id ELSE '' END,
                 CASE WHEN typeof(revision) = 'integer'
                            AND revision BETWEEN 0 AND 4294967295
                      THEN revision ELSE -1 END,
                 CASE WHEN typeof(history_sequence) = 'integer' AND history_sequence > 0
                      THEN history_sequence ELSE 0 END,
                 CASE WHEN typeof(event_digest) = 'blob' AND length(event_digest) = 32
                      THEN event_digest END,
                 CASE WHEN session_id IS NULL THEN NULL
                      WHEN typeof(session_id) = 'text'
                           AND length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
                      THEN session_id END,
                 CASE WHEN operation_id IS NULL THEN NULL
                      WHEN typeof(operation_id) = 'text'
                           AND length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512
                      THEN operation_id END,
                 CASE WHEN typeof(observed_at_unix_ns) = 'integer'
                            AND observed_at_unix_ns >= 0
                      THEN observed_at_unix_ns ELSE -1 END,
                 CASE WHEN worker_id IS NULL THEN NULL
                      WHEN typeof(worker_id) = 'text'
                           AND length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512
                      THEN worker_id END,
                 CASE WHEN turn_id IS NULL THEN NULL
                      WHEN typeof(turn_id) = 'text'
                           AND length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512
                      THEN turn_id END,
                 CASE WHEN state IN ('hot', 'archive', 'retired') THEN state ELSE '' END,
                 CASE WHEN typeof(block_id) = 'integer' AND block_id > 0
                      THEN block_id END,
                 CASE WHEN typeof(record_ordinal) = 'integer'
                            AND record_ordinal BETWEEN 0 AND 127
                      THEN record_ordinal END,
                 CASE WHEN typeof(record_digest) = 'blob' AND length(record_digest) = 32
                      THEN record_digest END,
                 block_id IS NULL, record_ordinal IS NULL, record_digest IS NULL,
                 session_id IS NULL, operation_id IS NULL,
                 worker_id IS NULL, turn_id IS NULL
             FROM agenturm_v4_observation_locators
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY
               AND history_sequence <= ?3
             ORDER BY revision DESC
             LIMIT 1",
            params![source_key, event_id, snapshot_sequence],
            raw_locator_from_row,
        )
        .optional()?;
    let locator = row
        .map(|raw| decode_locator(transaction, raw, None))
        .transpose()?;
    if let Some(locator) = &locator {
        verify_requested_scope(
            locator,
            requested_session_id,
            requested_worker_id,
            requested_turn_id,
        )?;
    }
    Ok(locator)
}

/// Reads the bounded archived locator set for one block. The D02 codec limits
/// each block to 128 records, so this query cannot materialize an unbounded
/// archive page. Callers must verify the decoded record bytes against these
/// exact rows before disclosure or integrity success.
pub(crate) fn archived_locators_for_block_in(
    transaction: &Transaction<'_>,
    block_id: i64,
) -> Result<Vec<ObservationLocator>, EvidenceLocatorError> {
    validate_schema_v4_or_v5(transaction)?;
    if block_id <= 0 {
        return Err(EvidenceLocatorError::InvalidInput("block ID"));
    }
    let count: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM agenturm_v4_observation_locators
         WHERE state = 'archive' AND block_id = ?1",
        [block_id],
        |row| row.get(0),
    )?;
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_BLOCK_RECORDS {
        return Err(EvidenceLocatorError::CorruptState(
            "archive block locator count is outside codec bounds",
        ));
    }
    let keys = {
        let mut statement = transaction.prepare(
            "SELECT source_key, event_id, revision
             FROM agenturm_v4_observation_locators
             WHERE state = 'archive' AND block_id = ?1
             ORDER BY record_ordinal
             LIMIT 129",
        )?;
        statement
            .query_map([block_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if keys.len() != usize::try_from(count).unwrap_or(usize::MAX) {
        return Err(EvidenceLocatorError::CorruptState(
            "archive block locator rows changed during validation",
        ));
    }
    let mut locators = Vec::with_capacity(keys.len());
    for (source_key, event_id, revision) in keys {
        let revision = u32::try_from(revision)
            .map_err(|_| EvidenceLocatorError::CorruptState("revision is out of range"))?;
        let locator = read_locator_exact_in(transaction, source_key, &event_id, revision, None)?
            .ok_or(EvidenceLocatorError::CorruptState(
                "archive block locator disappeared during validation",
            ))?;
        if !matches!(
            &locator.state,
            LocatorState::Archive {
                block_id: stored_block_id,
                ..
            } if *stored_block_id == block_id
        ) {
            return Err(EvidenceLocatorError::CorruptState(
                "archive locator block target changed during validation",
            ));
        }
        locators.push(locator);
    }
    Ok(locators)
}

fn ensure_unique_exact_revision(
    connection: &rusqlite::Connection,
    source_key: i64,
    event_id: &str,
    revision: u32,
    snapshot_sequence: Option<i64>,
) -> Result<(), EvidenceLocatorError> {
    let matches: i64 = connection.query_row(
        "SELECT COUNT(*)
         FROM agenturm_v4_observation_locators
         WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
           AND (?4 IS NULL OR history_sequence <= ?4)",
        params![source_key, event_id, i64::from(revision), snapshot_sequence],
        |row| row.get(0),
    )?;
    if matches > 1 {
        return Err(EvidenceLocatorError::CorruptState(
            "duplicate logical locator revision",
        ));
    }
    Ok(())
}

fn ensure_no_duplicate_eligible_revisions(
    connection: &rusqlite::Connection,
    source_key: i64,
    event_id: &str,
    snapshot_sequence: i64,
) -> Result<(), EvidenceLocatorError> {
    let has_duplicates: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1
             FROM agenturm_v4_observation_locators
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY
               AND history_sequence <= ?3
             GROUP BY revision
             HAVING COUNT(*) > 1
         )",
        params![source_key, event_id, snapshot_sequence],
        |row| row.get(0),
    )?;
    if has_duplicates {
        return Err(EvidenceLocatorError::CorruptState(
            "duplicate logical locator revision",
        ));
    }
    Ok(())
}

/// Performs metadata-only validation: locator field/state shape, source and
/// session linkage to block metadata, archive ordinal bounds and complete
/// ordinal coverage according to each block's stored `record_count`, plus
/// per-source manifest counts.
///
/// It does not read or decompress D02 frames, validate frame headers/checksums,
/// compare decoded envelope identity/sequence/digests with locator fields, or
/// prove a reverse one-to-one mapping between decoded envelopes and locators.
/// Candidate/source integrity validation must stream D02 blocks and compare
/// every decoded envelope with exactly one locator (and every archive locator
/// with exactly one envelope). The archive read path must use the D02 block-ID
/// helper documented above before decompression. The manifest is consistency
/// metadata only; it is not consulted by exact lookup and cannot authenticate
/// mutable database data.
pub(crate) fn validate_integrity(
    connection: &rusqlite::Connection,
) -> Result<(), EvidenceLocatorError> {
    validate_integrity_with_schema(connection, validate_schema)
}

pub(crate) fn validate_integrity_v5(
    connection: &rusqlite::Connection,
) -> Result<(), EvidenceLocatorError> {
    validate_integrity_with_schema(connection, validate_schema_v5)
}

fn validate_integrity_with_schema(
    connection: &rusqlite::Connection,
    validate: fn(&rusqlite::Connection) -> Result<(), EvidenceLocatorError>,
) -> Result<(), EvidenceLocatorError> {
    validate(connection)?;
    validate_manifest_counts(connection)?;

    let mut statement = connection.prepare(
        "SELECT
             CASE WHEN typeof(source_key) = 'integer' AND source_key > 0
                  THEN source_key ELSE 0 END,
             CASE WHEN typeof(event_id) = 'text'
                        AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                  THEN event_id ELSE '' END,
             CASE WHEN typeof(revision) = 'integer'
                        AND revision BETWEEN 0 AND 4294967295
                  THEN revision ELSE -1 END,
             CASE WHEN typeof(history_sequence) = 'integer' AND history_sequence > 0
                  THEN history_sequence ELSE 0 END,
             CASE WHEN typeof(event_digest) = 'blob' AND length(event_digest) = 32
                  THEN event_digest END,
             CASE WHEN session_id IS NULL THEN NULL
                  WHEN typeof(session_id) = 'text'
                       AND length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
                  THEN session_id END,
             CASE WHEN operation_id IS NULL THEN NULL
                  WHEN typeof(operation_id) = 'text'
                       AND length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512
                  THEN operation_id END,
             CASE WHEN typeof(observed_at_unix_ns) = 'integer'
                        AND observed_at_unix_ns >= 0
                  THEN observed_at_unix_ns ELSE -1 END,
             CASE WHEN worker_id IS NULL THEN NULL
                  WHEN typeof(worker_id) = 'text'
                       AND length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512
                  THEN worker_id END,
             CASE WHEN turn_id IS NULL THEN NULL
                  WHEN typeof(turn_id) = 'text'
                       AND length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512
                  THEN turn_id END,
             CASE WHEN state IN ('hot', 'archive', 'retired') THEN state ELSE '' END,
             CASE WHEN typeof(block_id) = 'integer' AND block_id > 0 THEN block_id END,
             CASE WHEN typeof(record_ordinal) = 'integer'
                        AND record_ordinal BETWEEN 0 AND 127
                  THEN record_ordinal END,
             CASE WHEN typeof(record_digest) = 'blob' AND length(record_digest) = 32
                  THEN record_digest END,
             block_id IS NULL, record_ordinal IS NULL, record_digest IS NULL,
             session_id IS NULL, operation_id IS NULL,
             worker_id IS NULL, turn_id IS NULL
         FROM agenturm_v4_observation_locators
         ORDER BY source_key, event_id COLLATE BINARY, revision",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let locator = decode_locator(connection, raw_locator_from_row(row)?, None)?;
        match &locator.state {
            LocatorState::Hot => validate_hot_observation(connection, &locator)?,
            LocatorState::Archive {
                block_id,
                record_ordinal,
                ..
            } => validate_archive_target(
                connection,
                locator.source_key,
                locator.session_id.as_deref(),
                *block_id,
                *record_ordinal,
            )?,
            LocatorState::Retired => validate_retired_observation(connection, &locator)?,
        }
    }
    validate_archive_slot_coverage(connection)
}

#[allow(clippy::type_complexity)]
fn validate_hot_observation(
    connection: &rusqlite::Connection,
    locator: &ObservationLocator,
) -> Result<(), EvidenceLocatorError> {
    let row: Option<(
        i64,
        Vec<u8>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
    )> = connection
        .query_row(
            "SELECT o.history_sequence, o.event_digest, o.worker_id, o.turn_id,
                        o.operation_id, o.observed_at_unix_ns,
                        CAST(s.session_id AS TEXT)
                 FROM agenturm_observations AS o
                 LEFT JOIN agenturm_v2_session_keys AS s
                   ON s.source_key = o.source_key AND s.session_key = o.session_key
                 WHERE o.source_key = ?1 AND o.event_id = ?2 COLLATE BINARY
                   AND o.revision = ?3",
            params![
                locator.source_key,
                locator.event_id,
                i64::from(locator.revision)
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
                ))
            },
        )
        .optional()?;
    let Some((sequence, digest, worker, turn, operation, timestamp, session)) = row else {
        return Err(EvidenceLocatorError::CorruptState(
            "hot locator has no retained observation row",
        ));
    };
    if u64::try_from(sequence).ok() != Some(locator.history_sequence)
        || digest.as_slice() != locator.event_digest
        || worker.as_deref() != locator.worker_id.as_deref()
        || turn.as_deref() != locator.turn_id.as_deref()
        || operation.as_deref() != locator.operation_id.as_deref()
        || u64::try_from(timestamp).ok() != Some(locator.observed_at_unix_ns)
        || session.as_deref() != locator.session_id.as_deref()
    {
        return Err(EvidenceLocatorError::CorruptState(
            "hot locator differs from its retained observation row",
        ));
    }
    Ok(())
}

/// Candidate-integrity entrypoint for callers that already own the validated
/// transaction. It performs the same bounded-memory v4 consistency scan.
pub(crate) fn validate_source_integrity_in(
    transaction: &Transaction<'_>,
) -> Result<(), EvidenceLocatorError> {
    validate_integrity(transaction)
}

pub(crate) fn validate_source_integrity_v5_in(
    transaction: &Transaction<'_>,
) -> Result<(), EvidenceLocatorError> {
    validate_integrity_v5(transaction)
}

struct RawLocator {
    source_key: i64,
    event_id: String,
    revision: i64,
    history_sequence: i64,
    event_digest: Option<Vec<u8>>,
    session_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    state: String,
    block_id: Option<i64>,
    record_ordinal: Option<i64>,
    record_digest: Option<Vec<u8>>,
    block_id_is_null: bool,
    ordinal_is_null: bool,
    record_digest_is_null: bool,
    session_id_is_null: bool,
    operation_id_is_null: bool,
    worker_id_is_null: bool,
    turn_id_is_null: bool,
}

fn raw_locator_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawLocator> {
    Ok(RawLocator {
        source_key: row.get(0)?,
        event_id: row.get(1)?,
        revision: row.get(2)?,
        history_sequence: row.get(3)?,
        event_digest: row.get(4)?,
        session_id: row.get(5)?,
        operation_id: row.get(6)?,
        observed_at_unix_ns: row.get(7)?,
        worker_id: row.get(8)?,
        turn_id: row.get(9)?,
        state: row.get(10)?,
        block_id: row.get(11)?,
        record_ordinal: row.get(12)?,
        record_digest: row.get(13)?,
        block_id_is_null: row.get(14)?,
        ordinal_is_null: row.get(15)?,
        record_digest_is_null: row.get(16)?,
        session_id_is_null: row.get(17)?,
        operation_id_is_null: row.get(18)?,
        worker_id_is_null: row.get(19)?,
        turn_id_is_null: row.get(20)?,
    })
}

fn decode_locator(
    connection: &rusqlite::Connection,
    raw: RawLocator,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<ObservationLocator, EvidenceLocatorError> {
    if raw.source_key <= 0
        || !valid_identifier(&raw.event_id, MAX_EVENT_ID_BYTES)
        || !(0..=MAX_REVISION).contains(&raw.revision)
        || raw.history_sequence <= 0
        || raw.observed_at_unix_ns < 0
    {
        return Err(EvidenceLocatorError::CorruptState(
            "locator identity or sequence is outside its bounds",
        ));
    }
    let event_digest = exact_digest(raw.event_digest, "event digest")?;
    let session_id = decode_optional_session_id(raw.session_id, raw.session_id_is_null)?;
    let operation_id =
        decode_optional_identity(raw.operation_id, raw.operation_id_is_null, "operation ID")?;
    let observed_at_unix_ns = u64::try_from(raw.observed_at_unix_ns)
        .map_err(|_| EvidenceLocatorError::CorruptState("observation timestamp is invalid"))?;
    let worker_id = decode_optional_identity(raw.worker_id, raw.worker_id_is_null, "worker ID")?;
    let turn_id = decode_optional_identity(raw.turn_id, raw.turn_id_is_null, "turn ID")?;
    let revision = u32::try_from(raw.revision)
        .map_err(|_| EvidenceLocatorError::CorruptState("revision is out of range"))?;
    let history_sequence = u64::try_from(raw.history_sequence)
        .map_err(|_| EvidenceLocatorError::CorruptState("history sequence is out of range"))?;
    validate_source_and_sequence(connection, raw.source_key, raw.history_sequence)?;
    stop_if_statement_budget_exceeded(budget)?;
    let state = match raw.state.as_str() {
        "hot" | "retired"
            if raw.block_id_is_null && raw.ordinal_is_null && raw.record_digest_is_null =>
        {
            if raw.block_id.is_some() || raw.record_ordinal.is_some() || raw.record_digest.is_some()
            {
                return Err(EvidenceLocatorError::CorruptState(
                    "non-archived locator carries archive fields",
                ));
            }
            if raw.state == "hot" {
                LocatorState::Hot
            } else {
                LocatorState::Retired
            }
        }
        "archive"
            if !raw.block_id_is_null && !raw.ordinal_is_null && !raw.record_digest_is_null =>
        {
            let block_id = raw.block_id.ok_or(EvidenceLocatorError::CorruptState(
                "archived locator block ID is invalid",
            ))?;
            let ordinal = raw
                .record_ordinal
                .ok_or(EvidenceLocatorError::CorruptState(
                    "archived locator ordinal is invalid",
                ))?;
            if block_id <= 0 || !(0..=MAX_RECORD_ORDINAL).contains(&ordinal) {
                return Err(EvidenceLocatorError::CorruptState(
                    "archived locator target is outside its bounds",
                ));
            }
            LocatorState::Archive {
                block_id,
                record_ordinal: u8::try_from(ordinal).map_err(|_| {
                    EvidenceLocatorError::CorruptState("record ordinal is out of range")
                })?,
                record_digest: exact_digest(raw.record_digest, "record digest")?,
            }
        }
        _ => {
            return Err(EvidenceLocatorError::CorruptState(
                "locator state and archive fields disagree",
            ));
        }
    };

    let locator = ObservationLocator {
        source_key: raw.source_key,
        session_id,
        event_id: raw.event_id,
        revision,
        history_sequence,
        event_digest,
        operation_id,
        observed_at_unix_ns,
        worker_id,
        turn_id,
        state,
    };
    if let LocatorState::Archive {
        block_id,
        record_ordinal,
        ..
    } = &locator.state
    {
        validate_archive_target(
            connection,
            locator.source_key,
            locator.session_id.as_deref(),
            *block_id,
            *record_ordinal,
        )?;
        stop_if_statement_budget_exceeded(budget)?;
        validate_slot_owner(
            connection,
            *block_id,
            *record_ordinal,
            locator.source_key,
            &locator.event_id,
            locator.revision,
        )?;
        stop_if_statement_budget_exceeded(budget)?;
    }
    Ok(locator)
}

#[allow(clippy::type_complexity)]
fn validate_archive_target(
    connection: &rusqlite::Connection,
    source_key: i64,
    session_id: Option<&str>,
    block_id: i64,
    record_ordinal: u8,
) -> Result<(), EvidenceLocatorError> {
    let row: Option<(Vec<u8>, Vec<u8>, Option<String>, bool, i64)> = connection
        .query_row(
            "SELECT
                 CASE WHEN typeof(source.source_id) = 'blob'
                            AND length(source.source_id) BETWEEN 1 AND 96
                      THEN source.source_id ELSE X'' END,
                 CASE WHEN typeof(block.source_id) = 'text'
                            AND length(CAST(block.source_id AS BLOB)) BETWEEN 1 AND 96
                      THEN CAST(block.source_id AS BLOB) ELSE X'' END,
                 CASE WHEN block.session_id IS NULL THEN NULL
                      WHEN typeof(block.session_id) = 'text'
                           AND length(CAST(block.session_id AS BLOB)) BETWEEN 1 AND 512
                      THEN block.session_id END,
                 block.session_id IS NULL,
                 CASE WHEN typeof(block.record_count) = 'integer'
                            AND block.record_count BETWEEN 1 AND 128
                      THEN block.record_count ELSE 0 END
             FROM agenturm_evidence_blocks AS block
             JOIN agenturm_v2_source_keys AS source ON source.source_key = ?1
             WHERE block.block_id = ?2
             LIMIT 1",
            params![source_key, block_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((
        source_identity,
        block_source,
        block_session_id,
        block_session_is_null,
        record_count,
    )) = row
    else {
        return Err(EvidenceLocatorError::CorruptState(
            "archived locator references a missing block or source",
        ));
    };
    if source_identity.is_empty()
        || block_source.is_empty()
        || source_identity != block_source
        || block_session_is_null != session_id.is_none()
        || block_session_id.as_deref() != session_id
        || record_count <= 0
        || record_count > MAX_BLOCK_RECORDS
        || i64::from(record_ordinal) >= record_count
    {
        return Err(EvidenceLocatorError::CorruptState(
            "archived locator does not match its block source and ordinal",
        ));
    }
    Ok(())
}

fn validate_slot_owner(
    connection: &rusqlite::Connection,
    block_id: i64,
    record_ordinal: u8,
    source_key: i64,
    event_id: &str,
    revision: u32,
) -> Result<(), EvidenceLocatorError> {
    let mut statement = connection.prepare(
        "SELECT
                 CASE WHEN typeof(source_key) = 'integer' AND source_key > 0
                      THEN source_key ELSE 0 END,
                 CASE WHEN typeof(event_id) = 'text'
                            AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                      THEN event_id ELSE '' END,
                 CASE WHEN typeof(revision) = 'integer'
                            AND revision BETWEEN 0 AND 4294967295
                      THEN revision ELSE -1 END
             FROM agenturm_v4_observation_locators
             WHERE state = 'archive' AND block_id = ?1 AND record_ordinal = ?2
             LIMIT 2",
    )?;
    let rows = statement
        .query_map(params![block_id, i64::from(record_ordinal)], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() != 1
        || rows[0].0 != source_key
        || rows[0].1 != event_id
        || rows[0].2 != i64::from(revision)
    {
        return Err(EvidenceLocatorError::CorruptState(
            "archive block ordinal does not have exactly one matching locator",
        ));
    }
    Ok(())
}

fn validate_archive_slot_coverage(
    connection: &rusqlite::Connection,
) -> Result<(), EvidenceLocatorError> {
    let mut statement = connection.prepare(
        "SELECT block_id, record_ordinal
         FROM agenturm_v4_observation_locators
         WHERE state = 'archive'
         ORDER BY block_id, record_ordinal",
    )?;
    let mut rows = statement.query([])?;
    let mut current_block = None;
    let mut expected_ordinal = 0i64;
    while let Some(row) = rows.next()? {
        let block_id: i64 = row.get(0)?;
        let ordinal: i64 = row.get(1)?;
        if current_block != Some(block_id) {
            if let Some(previous_block) = current_block
                && block_record_count(connection, previous_block)? != expected_ordinal
            {
                return Err(EvidenceLocatorError::CorruptState(
                    "archived locators do not cover every block ordinal",
                ));
            }
            current_block = Some(block_id);
            expected_ordinal = 0;
        }
        if ordinal != expected_ordinal {
            return Err(EvidenceLocatorError::CorruptState(
                "archived block ordinals are duplicated or noncontiguous",
            ));
        }
        expected_ordinal += 1;
    }
    if let Some(block_id) = current_block
        && block_record_count(connection, block_id)? != expected_ordinal
    {
        return Err(EvidenceLocatorError::CorruptState(
            "archived locators do not cover every block ordinal",
        ));
    }
    Ok(())
}

fn block_record_count(
    connection: &rusqlite::Connection,
    block_id: i64,
) -> Result<i64, EvidenceLocatorError> {
    connection
        .query_row(
            "SELECT CASE WHEN typeof(record_count) = 'integer'
                              AND record_count BETWEEN 1 AND 128
                         THEN record_count ELSE 0 END
             FROM agenturm_evidence_blocks
             WHERE block_id = ?1
             LIMIT 1",
            [block_id],
            |row| row.get(0),
        )
        .optional()?
        .filter(|count| *count > 0)
        .ok_or(EvidenceLocatorError::CorruptState(
            "archived locator block is missing or malformed",
        ))
}

fn validate_manifest_counts(connection: &rusqlite::Connection) -> Result<(), EvidenceLocatorError> {
    let mut statement = connection.prepare(
        "SELECT
             CASE WHEN typeof(manifest.source_key) = 'integer'
                            AND manifest.source_key > 0
                  THEN manifest.source_key ELSE 0 END,
             CASE WHEN typeof(manifest.locator_count) = 'integer'
                            AND manifest.locator_count > 0
                  THEN manifest.locator_count ELSE -1 END,
             (SELECT COUNT(*) FROM agenturm_v4_observation_locators AS locator
               WHERE locator.source_key = manifest.source_key)
         FROM agenturm_v4_locator_manifest AS manifest
         ORDER BY manifest.source_key",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let source_key: i64 = row.get(0)?;
        let manifest_count: i64 = row.get(1)?;
        let actual_count: i64 = row.get(2)?;
        if source_key <= 0 || manifest_count <= 0 || manifest_count != actual_count {
            return Err(EvidenceLocatorError::CorruptState(
                "source locator manifest count does not match stored logical revisions",
            ));
        }
    }

    let orphan_source: Option<i64> = connection
        .query_row(
            "SELECT locator.source_key
             FROM agenturm_v4_observation_locators AS locator
             LEFT JOIN agenturm_v4_locator_manifest AS manifest
               ON manifest.source_key = locator.source_key
             WHERE manifest.source_key IS NULL
             LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if orphan_source.is_some() {
        return Err(EvidenceLocatorError::CorruptState(
            "source locator manifest is missing",
        ));
    }
    Ok(())
}

fn validate_manifest_before_insert(
    transaction: &Transaction<'_>,
    source_key: i64,
) -> Result<(), EvidenceLocatorError> {
    let manifest_count: Option<i64> = transaction
        .query_row(
            "SELECT CASE WHEN typeof(locator_count) = 'integer' AND locator_count > 0
                         THEN locator_count ELSE -1 END
             FROM agenturm_v4_locator_manifest
             WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )
        .optional()?;
    match manifest_count {
        Some(count) if count > 0 => return Ok(()),
        Some(_) => {
            return Err(EvidenceLocatorError::CorruptState(
                "source locator manifest count is invalid before insert",
            ));
        }
        None => {}
    }
    let has_existing_locators: bool = transaction.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_v4_observation_locators
             WHERE source_key = ?1
         )",
        [source_key],
        |row| row.get(0),
    )?;
    if has_existing_locators {
        return Err(EvidenceLocatorError::CorruptState(
            "source locator manifest is missing before insert",
        ));
    }
    Ok(())
}

fn increment_manifest_in(
    transaction: &Transaction<'_>,
    source_key: i64,
) -> Result<(), EvidenceLocatorError> {
    let current: Option<i64> = transaction
        .query_row(
            "SELECT locator_count FROM agenturm_v4_locator_manifest WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(current) = current {
        let next = current
            .checked_add(1)
            .filter(|next| current > 0 && *next > 0)
            .ok_or(EvidenceLocatorError::CorruptState(
                "source locator manifest count overflowed",
            ))?;
        let updated = transaction.execute(
            "UPDATE agenturm_v4_locator_manifest
             SET locator_count = ?2
             WHERE source_key = ?1 AND locator_count = ?3",
            params![source_key, next, current],
        )?;
        if updated != 1 {
            return Err(EvidenceLocatorError::CorruptState(
                "source locator manifest changed during transaction",
            ));
        }
    } else {
        transaction.execute(
            "INSERT INTO agenturm_v4_locator_manifest(source_key, locator_count)
             VALUES (?1, 1)",
            [source_key],
        )?;
    }
    Ok(())
}

fn validate_state_target(
    transaction: &Transaction<'_>,
    source_key: i64,
    session_id: Option<&str>,
    state: &LocatorState,
) -> Result<(), EvidenceLocatorError> {
    if let LocatorState::Archive {
        block_id,
        record_ordinal,
        ..
    } = state
    {
        if *block_id <= 0 || i64::from(*record_ordinal) > MAX_RECORD_ORDINAL {
            return Err(EvidenceLocatorError::InvalidInput(
                "archive block or ordinal",
            ));
        }
        validate_archive_target(
            transaction,
            source_key,
            session_id,
            *block_id,
            *record_ordinal,
        )
        .map_err(|error| match error {
            EvidenceLocatorError::CorruptState(
                "archived locator references a missing block or source",
            ) => EvidenceLocatorError::InvalidInput("archive block or source"),
            other => other,
        })?;
    }
    Ok(())
}

fn state_columns(
    state: &LocatorState,
) -> (&'static str, Option<i64>, Option<i64>, Option<[u8; 32]>) {
    match state {
        LocatorState::Hot => ("hot", None, None, None),
        LocatorState::Archive {
            block_id,
            record_ordinal,
            record_digest,
        } => (
            "archive",
            Some(*block_id),
            Some(i64::from(*record_ordinal)),
            Some(*record_digest),
        ),
        LocatorState::Retired => ("retired", None, None, None),
    }
}

fn validate_locator(locator: &ObservationLocator) -> Result<(), EvidenceLocatorError> {
    validate_identity(locator.source_key, &locator.event_id)?;
    validate_requested_scope(
        locator.session_id.as_deref(),
        locator.worker_id.as_deref(),
        locator.turn_id.as_deref(),
    )?;
    validate_optional_identity(locator.operation_id.as_deref(), "operation ID")?;
    if locator.history_sequence == 0 || i64::try_from(locator.history_sequence).is_err() {
        return Err(EvidenceLocatorError::InvalidInput("history sequence"));
    }
    if i64::try_from(locator.observed_at_unix_ns).is_err() {
        return Err(EvidenceLocatorError::InvalidInput(
            "observed timestamp exceeds SQLite range",
        ));
    }
    match &locator.state {
        LocatorState::Archive {
            block_id,
            record_ordinal,
            ..
        } if *block_id <= 0 || i64::from(*record_ordinal) > MAX_RECORD_ORDINAL => {
            return Err(EvidenceLocatorError::InvalidInput(
                "archive block or ordinal",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn validate_identity(source_key: i64, event_id: &str) -> Result<(), EvidenceLocatorError> {
    if source_key <= 0 {
        return Err(EvidenceLocatorError::InvalidInput("source key"));
    }
    if !valid_identifier(event_id, MAX_EVENT_ID_BYTES) {
        return Err(EvidenceLocatorError::InvalidInput("event ID"));
    }
    Ok(())
}

fn validate_source_and_sequence(
    connection: &rusqlite::Connection,
    source_key: i64,
    history_sequence: i64,
) -> Result<(), EvidenceLocatorError> {
    let valid: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_v2_source_keys
             WHERE source_key = ?1 AND typeof(source_id) = 'blob'
               AND length(source_id) BETWEEN 1 AND 96
         ) AND EXISTS(
             SELECT 1
             FROM agenturm_v2_source_keys AS source
             JOIN agenturm_history_batches AS batch
               ON batch.sequence = ?2
             JOIN agenturm_ingest_receipts AS receipt
               ON receipt.request_id = batch.request_id
             WHERE source.source_key = ?1
               AND typeof(batch.sequence) = 'integer' AND batch.sequence > 0
               AND CAST(source.source_id AS TEXT) = receipt.source_id COLLATE BINARY
          )",
        params![source_key, history_sequence],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(EvidenceLocatorError::CorruptState(
            "locator source or history batch is missing",
        ));
    }
    Ok(())
}

fn validate_retired_observation(
    connection: &rusqlite::Connection,
    locator: &ObservationLocator,
) -> Result<(), EvidenceLocatorError> {
    let source_id: Option<String> = connection
        .query_row(
            "SELECT CAST(source_id AS TEXT)
             FROM agenturm_v2_source_keys
             WHERE source_key = ?1",
            [locator.source_key],
            |row| row.get(0),
        )
        .optional()?;
    let Some(source_id) = source_id else {
        return Err(EvidenceLocatorError::CorruptState(
            "retired locator source is missing",
        ));
    };
    let retired_digest = crate::replay_index::prior_event_digest_on_connection(
        connection,
        &source_id,
        &locator.event_id,
        locator.revision,
    )
    .map_err(|_| {
        EvidenceLocatorError::CorruptState("retired locator replay-index entry is invalid")
    })?;
    if retired_digest != Some(locator.event_digest) {
        return Err(EvidenceLocatorError::CorruptState(
            "retired locator differs from its replay-index digest",
        ));
    }
    Ok(())
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max_bytes
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(byte))
}

fn validate_requested_scope(
    session_id: Option<&str>,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<(), EvidenceLocatorError> {
    validate_optional_session_id(session_id)?;
    for (field, value) in [("worker ID", worker_id), ("turn ID", turn_id)] {
        if value.is_some_and(|value| !valid_identifier(value, MAX_IDENTITY_ID_BYTES)) {
            return Err(EvidenceLocatorError::InvalidInput(field));
        }
    }
    Ok(())
}

fn validate_optional_session_id(value: Option<&str>) -> Result<(), EvidenceLocatorError> {
    if value.is_some_and(|value| {
        value.is_empty() || value.len() > MAX_SESSION_ID_BYTES || value.contains('\0')
    }) {
        return Err(EvidenceLocatorError::InvalidInput("session ID"));
    }
    Ok(())
}

fn validate_optional_identity(
    value: Option<&str>,
    field: &'static str,
) -> Result<(), EvidenceLocatorError> {
    if value.is_some_and(|value| !valid_identifier(value, MAX_IDENTITY_ID_BYTES)) {
        return Err(EvidenceLocatorError::InvalidInput(field));
    }
    Ok(())
}

fn verify_requested_scope(
    locator: &ObservationLocator,
    session_id: Option<&str>,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> Result<(), EvidenceLocatorError> {
    if locator.session_id.as_deref() != session_id
        || locator.worker_id.as_deref() != worker_id
        || locator.turn_id.as_deref() != turn_id
    {
        return Err(EvidenceLocatorError::ScopeMismatch);
    }
    Ok(())
}

/// Re-checks envelope metadata against the locator after exact envelope bytes
/// have been decoded. The admission digest is not recomputed: kind payload bytes
/// are opaque here.
pub(crate) fn verify_envelope_metadata(
    locator: &ObservationLocator,
    envelope_operation_id: Option<&str>,
    envelope_observed_at_unix_ns: u64,
    envelope_worker_id: Option<&str>,
    envelope_turn_id: Option<&str>,
) -> Result<(), EvidenceLocatorError> {
    if locator.operation_id.as_deref() != envelope_operation_id
        || locator.observed_at_unix_ns != envelope_observed_at_unix_ns
        || locator.worker_id.as_deref() != envelope_worker_id
        || locator.turn_id.as_deref() != envelope_turn_id
    {
        return Err(EvidenceLocatorError::CorruptState(
            "decoded envelope metadata differs from its locator",
        ));
    }
    Ok(())
}

/// Checks exact source/session linkage between the locator and block metadata,
/// plus the access-domain fence, before decoding an archived block. Then use
/// `evidence_blocks::read_evidence_block_by_id_in` with the same expected owner
/// to validate the D02 frame, duplicated header, and checksum before
/// decompression.
pub(crate) fn validate_archive_scope_in(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    expected_source_id: &str,
    expected_session_id: Option<&str>,
    expected_access_domain: &str,
) -> Result<(), EvidenceLocatorError> {
    validate_archive_scope_with_schema(
        transaction,
        locator,
        expected_source_id,
        expected_session_id,
        expected_access_domain,
        validate_schema_v4_or_v5,
        None,
    )
}

pub(crate) fn validate_archive_scope_v5_in(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    expected_source_id: &str,
    expected_session_id: Option<&str>,
    expected_access_domain: &str,
    budget: StatementVmBudget<'_, '_>,
) -> Result<(), EvidenceLocatorError> {
    validate_archive_scope_with_schema(
        transaction,
        locator,
        expected_source_id,
        expected_session_id,
        expected_access_domain,
        validate_schema_v5,
        Some(budget),
    )
}

fn validate_archive_scope_with_schema(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    expected_source_id: &str,
    expected_session_id: Option<&str>,
    expected_access_domain: &str,
    validate: fn(&rusqlite::Connection) -> Result<(), EvidenceLocatorError>,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<(), EvidenceLocatorError> {
    validate(transaction)?;
    stop_if_statement_budget_exceeded(budget)?;
    validate_expected_block_scope(
        expected_source_id,
        expected_session_id,
        expected_access_domain,
    )?;
    if locator.session_id.as_deref() != expected_session_id {
        return Err(EvidenceLocatorError::ScopeMismatch);
    }
    let LocatorState::Archive {
        block_id,
        record_ordinal,
        ..
    } = &locator.state
    else {
        return Err(EvidenceLocatorError::InvalidInput(
            "locator is not in archive state",
        ));
    };
    let stored = read_locator_exact_in(
        transaction,
        locator.source_key,
        &locator.event_id,
        locator.revision,
        budget,
    )?
    .ok_or(EvidenceLocatorError::CorruptState(
        "archive scope locator is no longer stored",
    ))?;
    if stored != *locator {
        return Err(EvidenceLocatorError::CorruptState(
            "archive scope locator changed before block read",
        ));
    }
    validate_archive_target(
        transaction,
        locator.source_key,
        locator.session_id.as_deref(),
        *block_id,
        *record_ordinal,
    )?;
    stop_if_statement_budget_exceeded(budget)?;
    let row: Option<(Vec<u8>, Option<String>, bool, String)> = transaction
        .query_row(
            "SELECT
                 CASE WHEN typeof(source_id) = 'text'
                            AND length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96
                      THEN CAST(source_id AS BLOB) ELSE X'' END,
                 CASE WHEN session_id IS NULL THEN NULL
                      WHEN typeof(session_id) = 'text'
                           AND length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
                      THEN session_id END,
                 session_id IS NULL,
                 CASE WHEN typeof(access_domain) = 'text'
                            AND length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128
                      THEN access_domain ELSE '' END
             FROM agenturm_evidence_blocks
             WHERE block_id = ?1
             LIMIT 1",
            [*block_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    stop_if_statement_budget_exceeded(budget)?;
    let Some((block_source_id, block_session_id, session_is_null, access_domain)) = row else {
        return Err(EvidenceLocatorError::CorruptState(
            "archived locator block disappeared during scope validation",
        ));
    };
    if block_source_id.is_empty()
        || block_source_id != expected_source_id.as_bytes()
        || access_domain.is_empty()
        || access_domain != expected_access_domain
        || (session_is_null && block_session_id.is_some())
        || (!session_is_null && block_session_id.is_none())
        || block_session_id.as_deref() != expected_session_id
    {
        return Err(EvidenceLocatorError::ScopeMismatch);
    }
    Ok(())
}

fn validate_expected_block_scope(
    source_id: &str,
    session_id: Option<&str>,
    access_domain: &str,
) -> Result<(), EvidenceLocatorError> {
    if source_id.is_empty() || source_id.len() > 96 || source_id.contains('\0') {
        return Err(EvidenceLocatorError::InvalidInput("source ID"));
    }
    validate_optional_session_id(session_id)?;
    if access_domain.is_empty()
        || access_domain.len() > MAX_ACCESS_DOMAIN_BYTES
        || access_domain.contains('\0')
    {
        return Err(EvidenceLocatorError::InvalidInput("access domain"));
    }
    Ok(())
}

fn decode_optional_session_id(
    value: Option<String>,
    was_null: bool,
) -> Result<Option<String>, EvidenceLocatorError> {
    if was_null {
        if value.is_some() {
            return Err(EvidenceLocatorError::CorruptState(
                "nullable locator session has inconsistent storage",
            ));
        }
        return Ok(None);
    }
    let value = value.ok_or(EvidenceLocatorError::CorruptState(
        "nullable locator session is malformed",
    ))?;
    if value.is_empty() || value.len() > MAX_SESSION_ID_BYTES || value.contains('\0') {
        return Err(EvidenceLocatorError::CorruptState(
            "stored session ID is outside its bounds",
        ));
    }
    Ok(Some(value))
}

fn decode_optional_identity(
    value: Option<String>,
    was_null: bool,
    field: &'static str,
) -> Result<Option<String>, EvidenceLocatorError> {
    if was_null {
        if value.is_some() {
            return Err(EvidenceLocatorError::CorruptState(
                "nullable locator identity has inconsistent storage",
            ));
        }
        return Ok(None);
    }
    let value = value.ok_or(EvidenceLocatorError::CorruptState(
        "nullable locator identity is malformed",
    ))?;
    if !valid_identifier(&value, MAX_IDENTITY_ID_BYTES) {
        return Err(EvidenceLocatorError::CorruptState(match field {
            "worker ID" => "stored worker ID is outside its bounds",
            "operation ID" => "stored operation ID is outside its bounds",
            _ => "stored turn ID is outside its bounds",
        }));
    }
    Ok(Some(value))
}

/// Computes the archive record digest over the exact encoded envelope bytes.
/// This is deliberately separate from the admission `event_digest`.
pub(crate) fn record_digest_for_envelope(encoded_envelope: &[u8]) -> [u8; 32] {
    Sha256::digest(encoded_envelope).into()
}

/// Verifies an archived locator against the exact encoded envelope bytes after
/// the D02 block has been validated and decoded.
pub(crate) fn verify_archived_envelope_bytes(
    locator: &ObservationLocator,
    encoded_envelope: &[u8],
) -> Result<(), EvidenceLocatorError> {
    let LocatorState::Archive { record_digest, .. } = &locator.state else {
        return Err(EvidenceLocatorError::InvalidInput(
            "locator is not in archive state",
        ));
    };
    if &record_digest_for_envelope(encoded_envelope) != record_digest {
        return Err(EvidenceLocatorError::CorruptState(
            "record digest does not match exact encoded envelope bytes",
        ));
    }
    Ok(())
}

fn exact_digest(
    value: Option<Vec<u8>>,
    label: &'static str,
) -> Result<[u8; 32], EvidenceLocatorError> {
    value
        .ok_or(EvidenceLocatorError::CorruptState(match label {
            "event digest" => "event digest is not exactly 32 bytes",
            _ => "record digest is not exactly 32 bytes",
        }))?
        .try_into()
        .map_err(|_| {
            EvidenceLocatorError::CorruptState(match label {
                "event digest" => "event digest is not exactly 32 bytes",
                _ => "record digest is not exactly 32 bytes",
            })
        })
}

fn read_locator_exact_in(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    revision: u32,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<Option<ObservationLocator>, EvidenceLocatorError> {
    let row = transaction
        .query_row(
            "SELECT
                 CASE WHEN typeof(source_key) = 'integer' AND source_key > 0
                      THEN source_key ELSE 0 END,
                 CASE WHEN typeof(event_id) = 'text'
                            AND length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256
                      THEN event_id ELSE '' END,
                 CASE WHEN typeof(revision) = 'integer'
                            AND revision BETWEEN 0 AND 4294967295
                      THEN revision ELSE -1 END,
                 CASE WHEN typeof(history_sequence) = 'integer' AND history_sequence > 0
                      THEN history_sequence ELSE 0 END,
                 CASE WHEN typeof(event_digest) = 'blob' AND length(event_digest) = 32
                      THEN event_digest END,
                 CASE WHEN session_id IS NULL THEN NULL
                      WHEN typeof(session_id) = 'text'
                           AND length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512
                      THEN session_id END,
                 CASE WHEN operation_id IS NULL THEN NULL
                      WHEN typeof(operation_id) = 'text'
                           AND length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512
                      THEN operation_id END,
                 CASE WHEN typeof(observed_at_unix_ns) = 'integer'
                            AND observed_at_unix_ns >= 0
                      THEN observed_at_unix_ns ELSE -1 END,
                 CASE WHEN worker_id IS NULL THEN NULL
                      WHEN typeof(worker_id) = 'text'
                           AND length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512
                      THEN worker_id END,
                 CASE WHEN turn_id IS NULL THEN NULL
                      WHEN typeof(turn_id) = 'text'
                           AND length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512
                      THEN turn_id END,
                 CASE WHEN state IN ('hot', 'archive', 'retired') THEN state ELSE '' END,
                 CASE WHEN typeof(block_id) = 'integer' AND block_id > 0
                      THEN block_id END,
                 CASE WHEN typeof(record_ordinal) = 'integer'
                            AND record_ordinal BETWEEN 0 AND 127
                      THEN record_ordinal END,
                 CASE WHEN typeof(record_digest) = 'blob' AND length(record_digest) = 32
                      THEN record_digest END,
                 block_id IS NULL, record_ordinal IS NULL, record_digest IS NULL,
                 session_id IS NULL, operation_id IS NULL,
                 worker_id IS NULL, turn_id IS NULL
             FROM agenturm_v4_observation_locators
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
             LIMIT 1",
            params![source_key, event_id, i64::from(revision)],
            raw_locator_from_row,
        )
        .optional()?;
    stop_if_statement_budget_exceeded(budget)?;
    row.map(|raw| decode_locator(transaction, raw, budget))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().expect("open locator fixture");
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                  CREATE TABLE agenturm_v2_source_keys (
                      source_key INTEGER PRIMARY KEY NOT NULL CHECK(source_key > 0),
                      source_id BLOB NOT NULL
                  );
                  CREATE TABLE agenturm_ingest_receipts (
                      request_id TEXT PRIMARY KEY NOT NULL,
                      source_id TEXT NOT NULL
                  );
                  CREATE TABLE agenturm_history_batches (
                       sequence INTEGER PRIMARY KEY NOT NULL CHECK(sequence > 0),
                       request_id TEXT NOT NULL
                   );
                  CREATE TABLE agenturm_v2_session_keys (
                      source_key INTEGER NOT NULL,
                      session_key INTEGER NOT NULL,
                      session_id BLOB NOT NULL,
                      PRIMARY KEY(source_key, session_key)
                  );
                  CREATE TABLE agenturm_observations (
                      source_key INTEGER NOT NULL,
                      event_id TEXT NOT NULL,
                      revision INTEGER NOT NULL,
                      history_sequence INTEGER NOT NULL,
                      event_digest BLOB NOT NULL,
                      worker_id TEXT,
                      turn_id TEXT,
                      operation_id TEXT,
                      observed_at_unix_ns INTEGER NOT NULL,
                      session_key INTEGER,
                      PRIMARY KEY(source_key, event_id, revision)
                  );
                 CREATE TABLE agenturm_evidence_blocks (
                     block_id INTEGER PRIMARY KEY,
                     source_id TEXT NOT NULL,
                     session_id TEXT,
                     access_domain TEXT NOT NULL,
                     record_count INTEGER NOT NULL
                 );
                 INSERT INTO agenturm_v2_source_keys(source_key, source_id)
                     VALUES (1, X'736f757263652e61');
                  INSERT INTO agenturm_ingest_receipts(request_id, source_id)
                      VALUES ('request.a', 'source.a');
                  INSERT INTO agenturm_history_batches(sequence, request_id)
                      VALUES (10, 'request.a'), (11, 'request.a');
                 INSERT INTO agenturm_evidence_blocks
                     (block_id, source_id, session_id, access_domain, record_count)
                     VALUES (7, 'source.a', NULL, 'private', 1);",
            )
            .expect("install bounded parent fixtures");
        connection
            .execute_batch(SCHEMA_FRAGMENT)
            .expect("install exact v4 locator schema");
        connection
            .execute_batch(crate::replay_index::SCHEMA_FRAGMENT)
            .expect("install replay-index fixture schema");
        connection
    }

    fn locator(state: LocatorState) -> ObservationLocator {
        ObservationLocator {
            source_key: 1,
            session_id: None,
            event_id: "event/one".to_owned(),
            revision: 0,
            history_sequence: 10,
            event_digest: [0x5a; 32],
            operation_id: None,
            observed_at_unix_ns: 0,
            worker_id: None,
            turn_id: None,
            state,
        }
    }

    #[test]
    fn v2_d03_locator_state_changes_preserve_manifest_and_exact_snapshot_lookup() {
        let mut connection = database();
        connection
            .execute(
                "UPDATE agenturm_evidence_blocks SET session_id = 'session.a' WHERE block_id = 7",
                [],
            )
            .expect("bind archive block to the locator session");
        let mut initial = locator(LocatorState::Hot);
        initial.session_id = Some("session.a".to_owned());
        initial.operation_id = Some("operation/one".to_owned());
        initial.observed_at_unix_ns = 88_000;
        let transaction = connection
            .transaction()
            .expect("begin locator state fixture");
        assert_eq!(
            insert_locator_in(&transaction, &initial).expect("insert new logical revision"),
            LocatorWriteOutcome::Inserted
        );
        assert_eq!(
            insert_locator_in(&transaction, &initial).expect("idempotent exact replay"),
            LocatorWriteOutcome::Replay
        );
        assert!(
            !set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Hot
            )
            .expect("exact hot replay is a no-op")
        );
        assert_eq!(
            lookup_locator_in(
                &transaction,
                1,
                Some("session.a"),
                "event/one",
                0,
                Some(9),
                None,
                None,
            )
            .expect("pre-revision snapshot"),
            None
        );
        assert_eq!(
            lookup_locator_in(
                &transaction,
                1,
                Some("session.a"),
                "event/one",
                0,
                Some(10),
                None,
                None,
            )
            .expect("exact snapshot"),
            Some(initial.clone())
        );

        let encoded_envelope = b"exact encoded envelope bytes";
        let archive_digest = record_digest_for_envelope(encoded_envelope);
        assert!(
            set_locator_archive_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                7,
                0,
                encoded_envelope
            )
            .expect("move exact revision to archive")
        );
        let archived_locator = lookup_locator_in(
            &transaction,
            1,
            Some("session.a"),
            "event/one",
            0,
            None,
            None,
            None,
        )
        .expect("read archived locator")
        .expect("archived locator remains present");
        assert_eq!(
            archived_locator.state,
            LocatorState::Archive {
                block_id: 7,
                record_ordinal: 0,
                record_digest: archive_digest,
            }
        );
        verify_archived_envelope_bytes(&archived_locator, encoded_envelope)
            .expect("record digest covers exact envelope bytes");
        assert!(matches!(
            verify_archived_envelope_bytes(&archived_locator, b"different envelope"),
            Err(EvidenceLocatorError::CorruptState(
                "record digest does not match exact encoded envelope bytes"
            ))
        ));
        assert!(
            !set_locator_archive_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                7,
                0,
                encoded_envelope
            )
            .expect("exact archive replay is a no-op")
        );
        assert!(matches!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Hot
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        assert!(matches!(
            set_locator_archive_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                7,
                0,
                b"replacement encoded envelope"
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        assert!(matches!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Retired
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        let stored = lookup_locator_in(
            &transaction,
            1,
            Some("session.a"),
            "event/one",
            0,
            None,
            None,
            None,
        )
        .expect("read retired exact locator")
        .expect("retired locator remains stored");
        assert!(matches!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Retired
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        assert!(matches!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Hot
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        assert!(
            !set_locator_archive_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                7,
                0,
                encoded_envelope
            )
            .expect("exact archived replay is a no-op")
        );
        assert!(matches!(stored.state, LocatorState::Archive { .. }));
        assert_eq!(stored.history_sequence, 10);
        assert_eq!(stored.event_digest, [0x5a; 32]);
        assert_eq!(stored.operation_id, initial.operation_id);
        assert_eq!(stored.observed_at_unix_ns, initial.observed_at_unix_ns);
        assert_eq!(stored.session_id, initial.session_id);

        let count: i64 = transaction
            .query_row(
                "SELECT locator_count FROM agenturm_v4_locator_manifest WHERE source_key = 1",
                [],
                |row| row.get(0),
            )
            .expect("read logical-row manifest count");
        assert_eq!(count, 1, "state changes do not change logical row count");
        crate::replay_index::record_retired_event_in(
            &transaction,
            "source.a",
            "event/one",
            0,
            [0x5a; 32],
        )
        .expect("record matching retired replay-index entry");
        validate_integrity(&transaction).expect("validate retired locator and manifest");
        transaction.commit().expect("commit locator state fixture");
    }

    #[test]
    fn v2_d03_hot_can_retire_directly_but_retired_state_cannot_revive() {
        let mut connection = database();
        let transaction = connection
            .transaction()
            .expect("begin direct retirement fixture");
        let hot = locator(LocatorState::Hot);
        insert_locator_in(&transaction, &hot).expect("insert hot revision");
        assert!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Retired
            )
            .expect("hot revision may retire directly")
        );
        assert!(matches!(
            set_locator_state_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                LocatorState::Hot
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        assert!(matches!(
            set_locator_archive_in(
                &transaction,
                1,
                "event/one",
                0,
                10,
                [0x5a; 32],
                7,
                0,
                b"late archive"
            ),
            Err(EvidenceLocatorError::InvalidTransition)
        ));
        transaction
            .commit()
            .expect("commit direct retirement fixture");
    }

    #[test]
    fn v2_d03_scope_checks_session_worker_turn_and_envelope_metadata() {
        let mut connection = database();
        let mut expected = locator(LocatorState::Hot);
        expected.worker_id = Some("worker/a".to_owned());
        expected.turn_id = Some("turn/a".to_owned());
        expected.operation_id = Some("operation/a".to_owned());
        expected.observed_at_unix_ns = 123_456;
        let transaction = connection
            .transaction()
            .expect("begin worker-turn scope fixture");
        insert_locator_in(&transaction, &expected).expect("insert scoped locator");

        assert_eq!(
            lookup_locator_in(
                &transaction,
                1,
                None,
                "event/one",
                0,
                Some(10),
                Some("worker/a"),
                Some("turn/a")
            )
            .expect("authorized scope check happens before returning locator"),
            Some(expected.clone())
        );
        assert!(matches!(
            lookup_locator_in(
                &transaction,
                1,
                Some("session/other"),
                "event/one",
                0,
                Some(10),
                Some("worker/a"),
                Some("turn/a")
            ),
            Err(EvidenceLocatorError::ScopeMismatch)
        ));
        assert!(matches!(
            lookup_locator_in(
                &transaction,
                1,
                None,
                "event/one",
                0,
                Some(10),
                Some("worker/other"),
                Some("turn/a")
            ),
            Err(EvidenceLocatorError::ScopeMismatch)
        ));
        assert!(matches!(
            verify_envelope_metadata(
                &expected,
                Some("operation/a"),
                123_456,
                Some("worker/a"),
                Some("turn/other")
            ),
            Err(EvidenceLocatorError::CorruptState(
                "decoded envelope metadata differs from its locator"
            ))
        ));
        verify_envelope_metadata(
            &expected,
            Some("operation/a"),
            123_456,
            Some("worker/a"),
            Some("turn/a"),
        )
        .expect("decoded envelope repeats the exact locator metadata");
        assert!(matches!(
            verify_envelope_metadata(
                &expected,
                Some("operation/other"),
                123_456,
                Some("worker/a"),
                Some("turn/a")
            ),
            Err(EvidenceLocatorError::CorruptState(
                "decoded envelope metadata differs from its locator"
            ))
        ));
        assert!(matches!(
            verify_envelope_metadata(
                &expected,
                Some("operation/a"),
                123_457,
                Some("worker/a"),
                Some("turn/a")
            ),
            Err(EvidenceLocatorError::CorruptState(
                "decoded envelope metadata differs from its locator"
            ))
        ));
        transaction.commit().expect("commit worker-turn fixture");
    }

    #[test]
    fn v2_d03_archive_source_session_and_access_domain_check_uses_headers() {
        let mut connection = database();
        let mut archived = locator(LocatorState::Hot);
        archived.session_id = Some("session.a".to_owned());
        let transaction = connection
            .transaction()
            .expect("begin archive scope fixture");
        transaction
            .execute(
                "UPDATE agenturm_evidence_blocks SET session_id = 'session.a' WHERE block_id = 7",
                [],
            )
            .expect("bind block to the expected session");
        insert_archived_locator_in(&transaction, &archived, 7, 0, b"archive envelope")
            .expect("insert archived locator with exact-byte digest");
        let archived = lookup_locator_in(
            &transaction,
            1,
            Some("session.a"),
            "event/one",
            0,
            None,
            None,
            None,
        )
        .expect("read locator in requested session")
        .expect("archive locator remains present");
        validate_archive_scope_in(
            &transaction,
            &archived,
            "source.a",
            Some("session.a"),
            "private",
        )
        .expect("match owner scope without decoding block bytes");
        assert!(matches!(
            validate_archive_scope_in(
                &transaction,
                &archived,
                "source.a",
                Some("session.other"),
                "private"
            ),
            Err(EvidenceLocatorError::ScopeMismatch)
        ));
        transaction.commit().expect("commit archive scope fixture");
    }

    #[test]
    fn v2_d03_missing_referenced_block_is_corruption() {
        let mut connection = database();
        connection
            .execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("disable foreign keys only for corruption fixture");
        let transaction = connection
            .transaction()
            .expect("begin missing-block fixture");
        insert_locator_in(&transaction, &locator(LocatorState::Hot))
            .expect("insert admitted hot locator");
        transaction
            .execute(
                "UPDATE agenturm_v4_observation_locators
                 SET state = 'archive', block_id = 404, record_ordinal = 0,
                     record_digest = zeroblob(32)
                 WHERE source_key = 1 AND event_id = 'event/one' AND revision = 0",
                [],
            )
            .expect("tamper locator to reference an absent block");
        assert!(matches!(
            lookup_locator_in(&transaction, 1, None, "event/one", 0, None, None, None),
            Err(EvidenceLocatorError::CorruptState(
                "archived locator references a missing block or source"
            ))
        ));
        transaction
            .rollback()
            .expect("discard missing-block fixture");
    }

    #[test]
    fn v2_d03_sequence_must_belong_to_locator_source_receipt() {
        let mut connection = database();
        connection
            .execute_batch(
                "INSERT INTO agenturm_v2_source_keys(source_key, source_id)
                     VALUES (2, X'736f757263652e62');
                 INSERT INTO agenturm_ingest_receipts(request_id, source_id)
                     VALUES ('request.b', 'source.b');
                 INSERT INTO agenturm_history_batches(sequence, request_id)
                     VALUES (12, 'request.b');",
            )
            .expect("install second source receipt");
        let transaction = connection
            .transaction()
            .expect("begin cross-source sequence fixture");
        let mut mismatched = locator(LocatorState::Hot);
        mismatched.history_sequence = 12;
        assert!(matches!(
            insert_locator_in(&transaction, &mismatched),
            Err(EvidenceLocatorError::InvalidInput(
                "source key or history sequence"
            ))
        ));
        transaction
            .rollback()
            .expect("discard cross-source sequence fixture");
    }

    #[test]
    fn v2_d03_slot_archive_locators_cover_block_ordinals_one_to_one() {
        let mut connection = database();
        let archive = locator(LocatorState::Hot);
        let transaction = connection
            .transaction()
            .expect("begin archive locator fixture");
        insert_archived_locator_in(&transaction, &archive, 7, 0, b"record zero")
            .expect("insert archived locator");
        validate_integrity(&transaction).expect("validate one-to-one archive mapping");

        let mut duplicate_slot = locator(LocatorState::Hot);
        duplicate_slot.event_id = "event/two".to_owned();
        duplicate_slot.revision = 1;
        duplicate_slot.history_sequence = 11;
        duplicate_slot.event_digest = [0x11; 32];
        assert!(matches!(
            insert_archived_locator_in(&transaction, &duplicate_slot, 7, 0, b"duplicate slot"),
            Err(EvidenceLocatorError::Sqlite(_))
        ));
        transaction
            .rollback()
            .expect("rollback duplicate slot attempt");
    }

    #[test]
    fn v2_d03_integrity_rejects_incomplete_archived_block_coverage() {
        let mut connection = database();
        connection
            .execute(
                "UPDATE agenturm_evidence_blocks SET record_count = 2 WHERE block_id = 7",
                [],
            )
            .expect("make the parent envelope contain two ordinals");
        let archived = locator(LocatorState::Hot);
        let transaction = connection
            .transaction()
            .expect("begin incomplete envelope fixture");
        insert_archived_locator_in(&transaction, &archived, 7, 0, b"record zero")
            .expect("insert only the first ordinal");
        assert!(matches!(
            validate_integrity(&transaction),
            Err(EvidenceLocatorError::CorruptState(
                "archived locators do not cover every block ordinal"
            ))
        ));
        transaction.rollback().expect("discard incomplete fixture");
    }

    #[test]
    fn v2_d03_integrity_rejects_manifest_count_drift() {
        let mut connection = database();
        let transaction = connection.transaction().expect("begin manifest fixture");
        insert_locator_in(&transaction, &locator(LocatorState::Hot))
            .expect("insert logical revision");
        transaction
            .execute(
                "UPDATE agenturm_v4_locator_manifest
                 SET locator_count = 2 WHERE source_key = 1",
                [],
            )
            .expect("tamper consistency-only manifest");
        assert!(matches!(
            validate_integrity(&transaction),
            Err(EvidenceLocatorError::CorruptState(
                "source locator manifest count does not match stored logical revisions"
            ))
        ));
        transaction.rollback().expect("discard manifest corruption");
    }

    #[test]
    fn v2_d03_latest_locator_orders_by_revision_after_sequence_eligibility() {
        let mut connection = database();
        let mut lower_revision = locator(LocatorState::Hot);
        lower_revision.revision = 1;
        lower_revision.history_sequence = 11;
        lower_revision.event_digest = [0x11; 32];
        let mut higher_revision = locator(LocatorState::Retired);
        higher_revision.revision = 2;
        higher_revision.history_sequence = 10;
        higher_revision.event_digest = [0x22; 32];

        let transaction = connection
            .transaction()
            .expect("begin exact winner fixture");
        insert_locator_in(&transaction, &lower_revision).expect("insert lower revision");
        insert_locator_in(&transaction, &higher_revision).expect("insert higher revision");
        transaction
            .execute(
                "INSERT INTO agenturm_observations
                     (source_key, event_id, revision, history_sequence, event_digest,
                      observed_at_unix_ns)
                 VALUES (1, 'event/one', 1, 11, ?1, 0)",
                [lower_revision.event_digest.as_slice()],
            )
            .expect("insert retained observation for hot locator");
        crate::replay_index::record_retired_event_in(
            &transaction,
            "source.a",
            "event/one",
            2,
            higher_revision.event_digest,
        )
        .expect("record matching retired replay-index winner");
        assert_eq!(
            latest_locator_in(&transaction, 1, None, "event/one", 9, None, None)
                .expect("no revision is eligible"),
            None
        );
        assert_eq!(
            latest_locator_in(&transaction, 1, None, "event/one", 10, None, None)
                .expect("revision two is eligible at its earlier batch"),
            Some(higher_revision.clone())
        );
        assert_eq!(
            latest_locator_in(&transaction, 1, None, "event/one", 11, None, None)
                .expect("higher revision wins despite lower sequence"),
            Some(higher_revision)
        );
        validate_integrity(&transaction).expect("validate both logical revisions");
        transaction
            .execute(
                "DELETE FROM agenturm_v3_replay_blocks
                 WHERE source_id = 'source.a' AND last_event_id = 'event/one'",
                [],
            )
            .expect("remove retired replay-index evidence");
        assert!(matches!(
            validate_integrity(&transaction),
            Err(EvidenceLocatorError::CorruptState(
                "retired locator differs from its replay-index digest"
            ))
        ));
        transaction.commit().expect("commit exact winner fixture");
    }

    #[test]
    fn v2_d03_exact_and_sequence_lookup_reject_duplicate_logical_revisions() {
        let connection = Connection::open_in_memory().expect("open duplicate fixture");
        connection
            .execute_batch(
                "CREATE TABLE agenturm_v4_observation_locators (
                     source_key INTEGER,
                     event_id TEXT,
                     revision INTEGER,
                     history_sequence INTEGER
                 );
                 INSERT INTO agenturm_v4_observation_locators
                     VALUES (1, 'event/one', 2, 10), (1, 'event/one', 2, 11);",
            )
            .expect("install duplicate rows without the production primary key");
        assert!(matches!(
            ensure_unique_exact_revision(&connection, 1, "event/one", 2, None),
            Err(EvidenceLocatorError::CorruptState(
                "duplicate logical locator revision"
            ))
        ));
        assert!(matches!(
            ensure_no_duplicate_eligible_revisions(&connection, 1, "event/one", 11),
            Err(EvidenceLocatorError::CorruptState(
                "duplicate logical locator revision"
            ))
        ));
        ensure_no_duplicate_eligible_revisions(&connection, 1, "event/one", 10)
            .expect("a single eligible row is not a duplicate");
    }

    #[test]
    fn v2_d03_locator_schema_validation_rejects_drift() {
        let connection = Connection::open_in_memory().expect("open malformed schema fixture");
        connection
            .execute_batch(
                "CREATE TABLE agenturm_v4_observation_locators (
                     source_key INTEGER,
                     event_id TEXT,
                     revision INTEGER
                 );",
            )
            .expect("install deliberately incomplete locator table");
        assert!(matches!(
            validate_schema(&connection),
            Err(EvidenceLocatorError::SchemaMismatch)
        ));
    }
}
