//! Restartable versioned migration framework for the opt-in Storage V2 candidate.
//!
//! The source store is only ever read through a private consistent snapshot in
//! a temporary directory; it is never opened writable or modified. Migration
//! progress and source identity are committed atomically to a sibling SQLite
//! journal (`<candidate>.migration-state.sqlite`) before each phase/step. The
//! candidate database is a separate schema-36 file that is validated for shape,
//! version, integrity and logical equivalence before the journal becomes
//! `ready`.
//!
//! Source snapshots use SQLite's online backup API inside a pinned read
//! transaction; caller WAL/SHM/journal files are never written or created by
//! this module.

use rusqlite::backup::{Backup, StepResult};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

/// Reserved schema version for the opt-in V2 candidate database.
pub const V2_SCHEMA_VERSION: i64 = 36;
/// Supported read-only baseline source schema version.
pub const V2_SOURCE_SCHEMA_VERSION: i64 = 35;
/// Format marker used by the schema-35 baseline and the C01 schema-36 candidate.
pub const V2_FORMAT_MARKER: &str = "agenturm.observation-store.v33";
/// Version of the sidecar migration journal schema.
pub const MIGRATION_STATE_SCHEMA_VERSION: i64 = 1;
pub const DEFAULT_COPY_BATCH_ROWS: usize = 128;
pub const MAX_COPY_BATCH_ROWS: usize = 1024;
const MAX_QUERY_TRANSITIONS: usize = 4096;
const MAX_STATE_PROGRESS_BYTES: usize = 64 * 1024;
const MAX_TABLE_NAME_BYTES: usize = 256;
const MAX_CURSOR_VALUES: usize = 32;
const MAX_CURSOR_TEXT_BYTES: usize = 4096;
const MAX_CURSOR_BLOB_HEX_BYTES: usize = 8192;
const MAX_FAILURE_CODE_BYTES: usize = 64;
const MAX_TABLES: u64 = 1024;
const SNAPSHOT_ATTEMPTS: usize = 3;
const SNAPSHOT_CHUNK_BYTES: usize = 1024 * 1024;

static SNAPSHOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

const PAGES_PER_STEP: i32 = 128;
const BACKUP_BUSY_WAIT: Duration = Duration::from_secs(5);
const BACKUP_RETRY_DELAY: Duration = Duration::from_millis(10);

const STATE_SCHEMA_SQL: &str = "
CREATE TABLE agenturm_v2_migration_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK(singleton = 1),
    schema_version INTEGER NOT NULL CHECK(schema_version = 1),
    sequence INTEGER NOT NULL CHECK(sequence >= 1),
    phase TEXT NOT NULL CHECK(phase IN ('pending','copying','verifying','ready','failed')),
    progress_json TEXT NOT NULL CHECK(length(CAST(progress_json AS BLOB)) <= 65536),
    source_schema_version INTEGER NOT NULL CHECK(source_schema_version = 35),
    source_schema_sha256 TEXT NOT NULL CHECK(length(source_schema_sha256) = 64),
    source_snapshot_sha256 TEXT NOT NULL CHECK(length(source_snapshot_sha256) = 64),
    updated_at_unix_ns INTEGER NOT NULL CHECK(updated_at_unix_ns >= 0),
    failed_from TEXT CHECK(failed_from IN ('pending','copying','verifying','ready')),
    failure_code TEXT CHECK(failure_code IS NULL OR length(failure_code) BETWEEN 1 AND 64),
    CHECK ((phase = 'failed') = (failed_from IS NOT NULL AND failure_code IS NOT NULL))
);
CREATE TABLE agenturm_v2_migration_transitions (
    sequence INTEGER PRIMARY KEY NOT NULL CHECK(sequence >= 1),
    phase TEXT NOT NULL CHECK(phase IN ('pending','copying','verifying','ready','failed')),
    progress_json TEXT NOT NULL CHECK(length(CAST(progress_json AS BLOB)) <= 65536),
    source_schema_version INTEGER NOT NULL CHECK(source_schema_version = 35),
    source_schema_sha256 TEXT NOT NULL CHECK(length(source_schema_sha256) = 64),
    source_snapshot_sha256 TEXT NOT NULL CHECK(length(source_snapshot_sha256) = 64),
    recorded_at_unix_ns INTEGER NOT NULL CHECK(recorded_at_unix_ns >= 0),
    failed_from TEXT CHECK(failed_from IS NULL OR failed_from IN ('pending','copying','verifying','ready')),
    failure_code TEXT CHECK(failure_code IS NULL OR length(failure_code) BETWEEN 1 AND 64),
    CHECK ((phase = 'failed') = (failed_from IS NOT NULL AND failure_code IS NOT NULL))
);
";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhase {
    Pending,
    Copying,
    Verifying,
    Ready,
    Failed,
}

impl MigrationPhase {
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::Copying,
        Self::Verifying,
        Self::Ready,
        Self::Failed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Copying => "copying",
            Self::Verifying => "verifying",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "copying" => Some(Self::Copying),
            "verifying" => Some(Self::Verifying),
            "ready" => Some(Self::Ready),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorValue {
    Null,
    Integer(i64),
    RealBits(u64),
    Text(String),
    BlobHex(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationProgress {
    pub tables_total: u64,
    pub tables_copied: u64,
    pub rows_copied: u64,
    pub current_table: Option<String>,
    pub current_table_rows: u64,
    pub copy_cursor: Option<Vec<CursorValue>>,
    pub tables_verified: u64,
    pub rows_verified: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceIdentity {
    pub schema_version: i64,
    pub schema_sha256: String,
    pub snapshot_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MigrationState {
    pub state_schema_version: i64,
    pub sequence: u64,
    pub phase: MigrationPhase,
    pub progress: MigrationProgress,
    pub source: SourceIdentity,
    pub updated_at_unix_ns: u64,
    pub failed_from: Option<MigrationPhase>,
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MigrationTransition {
    pub sequence: u64,
    pub phase: MigrationPhase,
    pub progress: MigrationProgress,
    pub source: SourceIdentity,
    pub recorded_at_unix_ns: u64,
    pub failed_from: Option<MigrationPhase>,
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MigrationResult {
    pub state: MigrationState,
    pub resumed: bool,
    pub already_ready: bool,
}

#[derive(Debug)]
pub enum MigrationError {
    InvalidInput(&'static str),
    SourceInvalid(&'static str),
    UnsupportedSourceSchema(i64),
    SourceChanged,
    SourceBusy(&'static str),
    StateInvalid(&'static str),
    CandidateInvalid(&'static str),
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
    InjectedFailure,
}

impl Display for MigrationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(formatter, "invalid migration input: {message}"),
            Self::SourceInvalid(message) => {
                write!(formatter, "invalid migration source: {message}")
            }
            Self::UnsupportedSourceSchema(version) => {
                write!(formatter, "unsupported migration source schema: {version}")
            }
            Self::SourceChanged => formatter.write_str("migration source changed since pending"),
            Self::SourceBusy(message) => write!(formatter, "migration source was busy: {message}"),
            Self::StateInvalid(message) => write!(formatter, "invalid migration state: {message}"),
            Self::CandidateInvalid(message) => {
                write!(formatter, "invalid migration candidate: {message}")
            }
            Self::Io(error) => Display::fmt(error, formatter),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Serialization(error) => Display::fmt(error, formatter),
            Self::InjectedFailure => formatter.write_str("injected migration failure"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<std::io::Error> for MigrationError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for MigrationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for MigrationError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

#[cfg(test)]
fn maybe_fault(point: &'static str, candidate: Option<&Path>) -> Result<(), MigrationError> {
    test_faults::maybe_fault(point, candidate)
}

#[cfg(not(test))]
fn maybe_fault(_point: &'static str, _candidate: Option<&Path>) -> Result<(), MigrationError> {
    Ok(())
}

#[cfg(test)]
fn take_interrupted() -> bool {
    test_faults::take_interrupted()
}

#[cfg(not(test))]
fn take_interrupted() -> bool {
    false
}

pub fn migration_state_path(candidate: impl AsRef<Path>) -> PathBuf {
    let candidate = candidate.as_ref();
    let mut state = candidate.as_os_str().to_os_string();
    state.push(".migration-state.sqlite");
    PathBuf::from(state)
}

/// Runs or resumes an opt-in migration from a read-only schema-35 source into a
/// separate schema-36 candidate database using the default bounded batch size.
pub fn migrate_to_v2_candidate(
    source: impl AsRef<Path>,
    candidate: impl AsRef<Path>,
) -> Result<MigrationResult, MigrationError> {
    migrate_to_v2_candidate_with_batch_rows(source, candidate, DEFAULT_COPY_BATCH_ROWS)
}

/// Runs or resumes an opt-in migration with a bounded copy batch size.
pub fn migrate_to_v2_candidate_with_batch_rows(
    source: impl AsRef<Path>,
    candidate: impl AsRef<Path>,
    batch_rows: usize,
) -> Result<MigrationResult, MigrationError> {
    if !(1..=MAX_COPY_BATCH_ROWS).contains(&batch_rows) {
        return Err(MigrationError::InvalidInput(
            "copy batch rows must be in 1..=1024",
        ));
    }
    let candidate = std::path::absolute(candidate.as_ref()).map_err(MigrationError::Io)?;
    let state_path = migration_state_path(&candidate);
    let result = run_migration(source.as_ref(), &candidate, batch_rows);
    if let Err(error) = &result {
        let interrupted = take_interrupted();
        record_failure_if_needed(&state_path, error, interrupted);
    }
    result
}

/// Reads and validates the migration journal for a candidate path.
pub fn read_migration_state(candidate: impl AsRef<Path>) -> Result<MigrationState, MigrationError> {
    let candidate = std::path::absolute(candidate.as_ref()).map_err(MigrationError::Io)?;
    let state_path = migration_state_path(&candidate);
    let connection = open_state_read_only(&state_path)?;
    validate_state_database(&connection)?;
    read_state_from_connection(&connection)
}

/// Reads a bounded number of the most recent transitions in chronological order.
pub fn read_migration_transitions(
    candidate: impl AsRef<Path>,
    limit: usize,
) -> Result<Vec<MigrationTransition>, MigrationError> {
    if !(1..=MAX_QUERY_TRANSITIONS).contains(&limit) {
        return Err(MigrationError::InvalidInput(
            "transition query limit must be in 1..=4096",
        ));
    }
    let candidate = std::path::absolute(candidate.as_ref()).map_err(MigrationError::Io)?;
    let state_path = migration_state_path(&candidate);
    let connection = open_state_read_only(&state_path)?;
    validate_state_database(&connection)?;
    let mut transitions = transitions_from_connection(&connection, limit)?;
    transitions.reverse();
    Ok(transitions)
}

/// Read-only handle over a validated schema-36 candidate database.
pub struct V2Candidate {
    connection: Connection,
}

impl V2Candidate {
    /// Candidate schema version (`36` for this framework).
    pub fn schema_version(&self) -> Result<i64, MigrationError> {
        self.connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|_| MigrationError::CandidateInvalid("candidate version is unavailable"))
    }

    /// Persisted baseline format marker.
    pub fn format_marker(&self) -> Result<String, MigrationError> {
        read_format_marker(&self.connection)
            .map_err(|_| {
                MigrationError::CandidateInvalid("candidate format marker is unavailable")
            })?
            .ok_or(MigrationError::CandidateInvalid(
                "candidate format marker is missing",
            ))
    }

    /// Named user tables in sorted order (SQLite internal tables omitted).
    pub fn table_names(&self) -> Result<Vec<String>, MigrationError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
            )
            .map_err(|_| MigrationError::CandidateInvalid("candidate tables are unavailable"))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|_| MigrationError::CandidateInvalid("candidate tables are unavailable"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| MigrationError::CandidateInvalid("candidate tables are unavailable"))?;
        Ok(rows)
    }

    /// Aggregate row count for one existing user table.
    pub fn table_row_count(&self, table: &str) -> Result<u64, MigrationError> {
        let known: bool = self
            .connection
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM sqlite_schema
                     WHERE type = 'table' AND name = ?1 AND name NOT LIKE 'sqlite_%'
                 )",
                [table],
                |row| row.get(0),
            )
            .map_err(|_| MigrationError::CandidateInvalid("candidate table lookup failed"))?;
        if !known {
            return Err(MigrationError::CandidateInvalid(
                "candidate table is not recognized",
            ));
        }
        let count: i64 = self
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", quote_identifier(table)),
                [],
                |row| row.get(0),
            )
            .map_err(|_| MigrationError::CandidateInvalid("candidate table count failed"))?;
        u64::try_from(count)
            .map_err(|_| MigrationError::CandidateInvalid("candidate table count is invalid"))
    }

    /// Runs SQLite's full integrity check without exposing a mutable connection.
    pub fn check_integrity(&self) -> Result<(), MigrationError> {
        if !database_integrity_passes(&self.connection)
            .map_err(|_| MigrationError::CandidateInvalid("candidate integrity check failed"))?
        {
            return Err(MigrationError::CandidateInvalid(
                "candidate integrity check failed",
            ));
        }
        Ok(())
    }
}

/// Opens and validates a schema-36 candidate database read-only.
pub fn open_v2_candidate(path: impl AsRef<Path>) -> Result<V2Candidate, MigrationError> {
    let connection = open_candidate_read_only(path.as_ref())?;
    validate_candidate_shape(&connection)?;
    if !database_integrity_passes(&connection)
        .map_err(|_| MigrationError::CandidateInvalid("candidate integrity check failed"))?
    {
        return Err(MigrationError::CandidateInvalid(
            "candidate integrity check failed",
        ));
    }
    Ok(V2Candidate { connection })
}

/// Full shape/version hook for the orchestrator's shared `validate_marked_shape`
/// path for schema version 36. Integrity checks stay in migration/open paths.
pub fn validate_candidate_shape(connection: &Connection) -> Result<(), MigrationError> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| MigrationError::CandidateInvalid("candidate version is unavailable"))?;
    if version != V2_SCHEMA_VERSION {
        return Err(MigrationError::CandidateInvalid(
            "candidate schema version is not 36",
        ));
    }
    crate::validate_marked_shape_base(connection, V2_SCHEMA_VERSION).map_err(|_| {
        MigrationError::CandidateInvalid("candidate schema shape is not recognized")
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// State journal
// ---------------------------------------------------------------------------

struct StateJournal {
    connection: Connection,
}

impl StateJournal {
    fn create(
        path: &Path,
        source: SourceIdentity,
        progress: MigrationProgress,
    ) -> Result<Self, MigrationError> {
        validate_source_identity(&source).map_err(|_| {
            MigrationError::StateInvalid("source identity cannot initialize migration state")
        })?;
        validate_phase_progress(MigrationPhase::Pending, &progress)?;
        let progress_json = encode_progress(&progress)?;
        let file = create_private_file(path).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                MigrationError::InvalidInput("migration state already exists")
            } else {
                MigrationError::Io(error)
            }
        })?;
        drop(file);
        let initialized = (|| -> Result<Self, MigrationError> {
            let mut connection = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|_| MigrationError::StateInvalid("migration state cannot be opened"))?;
            let _: String = connection
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
                .map_err(|_| MigrationError::StateInvalid("migration state journal unavailable"))?;
            connection
                .pragma_update(None, "synchronous", "FULL")
                .map_err(|_| MigrationError::StateInvalid("migration state sync unavailable"))?;
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| MigrationError::StateInvalid("migration state transaction failed"))?;
            transaction
                .execute_batch(STATE_SCHEMA_SQL)
                .map_err(|_| MigrationError::StateInvalid("migration state schema failed"))?;
            transaction
                .pragma_update(None, "user_version", MIGRATION_STATE_SCHEMA_VERSION)
                .map_err(|_| {
                    MigrationError::StateInvalid("migration state version update failed")
                })?;
            let timestamp = now_unix_ns();
            transaction
                .execute(
                    "INSERT INTO agenturm_v2_migration_state
                     (singleton, schema_version, sequence, phase, progress_json,
                      source_schema_version, source_schema_sha256, source_snapshot_sha256,
                      updated_at_unix_ns, failed_from, failure_code)
                     VALUES (1, ?1, 1, 'pending', ?2, ?3, ?4, ?5, ?6, NULL, NULL)",
                    params![
                        MIGRATION_STATE_SCHEMA_VERSION,
                        &progress_json,
                        source.schema_version,
                        &source.schema_sha256,
                        &source.snapshot_sha256,
                        timestamp as i64,
                    ],
                )
                .map_err(|_| MigrationError::StateInvalid("migration state row failed"))?;
            transaction
                .execute(
                    "INSERT INTO agenturm_v2_migration_transitions
                     (sequence, phase, progress_json, source_schema_version,
                      source_schema_sha256, source_snapshot_sha256,
                      recorded_at_unix_ns, failed_from, failure_code)
                     VALUES (1, 'pending', ?1, ?2, ?3, ?4, ?5, NULL, NULL)",
                    params![
                        &progress_json,
                        source.schema_version,
                        &source.schema_sha256,
                        &source.snapshot_sha256,
                        timestamp as i64,
                    ],
                )
                .map_err(|_| MigrationError::StateInvalid("migration pending transition failed"))?;
            transaction
                .commit()
                .map_err(|_| MigrationError::StateInvalid("migration state commit failed"))?;
            validate_state_database(&connection)?;
            Ok(Self { connection })
        })();
        if initialized.is_err() {
            let _ = fs::remove_file(path);
            let _ = remove_file_if_exists(&suffixed(path, "-journal"));
            let _ = remove_file_if_exists(&suffixed(path, "-wal"));
            let _ = remove_file_if_exists(&suffixed(path, "-shm"));
        }
        initialized
    }

    fn open_existing(path: &Path) -> Result<Self, MigrationError> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| MigrationError::StateInvalid("migration state cannot be opened"))?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(|_| MigrationError::StateInvalid("migration state sync unavailable"))?;
        validate_state_database(&connection)?;
        Ok(Self { connection })
    }

    fn current_state(&self) -> Result<MigrationState, MigrationError> {
        read_state_from_connection(&self.connection)
    }

    fn append(
        &mut self,
        phase: MigrationPhase,
        progress: MigrationProgress,
        failed_from: Option<MigrationPhase>,
        failure_code: Option<&str>,
    ) -> Result<MigrationState, MigrationError> {
        let progress_json = encode_progress(&progress)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| MigrationError::StateInvalid("migration state update failed"))?;
        let current = read_state_from_connection(&transaction)?;
        validate_transition(&current, phase, failed_from, failure_code)?;
        validate_phase_progress(phase, &progress)?;
        if phase == MigrationPhase::Failed {
            let from = failed_from.ok_or(MigrationError::StateInvalid(
                "failed transition needs its prior phase",
            ))?;
            validate_phase_progress(from, &progress)?;
        }
        let sequence = current
            .sequence
            .checked_add(1)
            .ok_or(MigrationError::StateInvalid("migration sequence overflow"))?;
        let timestamp = now_unix_ns().max(current.updated_at_unix_ns);
        let sequence_sql = i64::try_from(sequence)
            .map_err(|_| MigrationError::StateInvalid("migration sequence out of range"))?;
        let timestamp_sql = i64::try_from(timestamp)
            .map_err(|_| MigrationError::StateInvalid("migration timestamp out of range"))?;
        transaction
            .execute(
                "INSERT INTO agenturm_v2_migration_transitions
                 (sequence, phase, progress_json, source_schema_version,
                  source_schema_sha256, source_snapshot_sha256,
                  recorded_at_unix_ns, failed_from, failure_code)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    sequence_sql,
                    phase.as_str(),
                    &progress_json,
                    current.source.schema_version,
                    &current.source.schema_sha256,
                    &current.source.snapshot_sha256,
                    timestamp_sql,
                    failed_from.map(MigrationPhase::as_str),
                    failure_code,
                ],
            )
            .map_err(|_| MigrationError::StateInvalid("migration transition write failed"))?;
        transaction
            .execute(
                "UPDATE agenturm_v2_migration_state
                 SET sequence = ?1, phase = ?2, progress_json = ?3,
                     updated_at_unix_ns = ?4, failed_from = ?5, failure_code = ?6
                 WHERE singleton = 1",
                params![
                    sequence_sql,
                    phase.as_str(),
                    &progress_json,
                    timestamp_sql,
                    failed_from.map(MigrationPhase::as_str),
                    failure_code,
                ],
            )
            .map_err(|_| MigrationError::StateInvalid("migration state write failed"))?;
        transaction
            .commit()
            .map_err(|_| MigrationError::StateInvalid("migration state commit failed"))?;
        Ok(MigrationState {
            state_schema_version: MIGRATION_STATE_SCHEMA_VERSION,
            sequence,
            phase,
            progress,
            source: current.source,
            updated_at_unix_ns: timestamp,
            failed_from,
            failure_code: failure_code.map(str::to_owned),
        })
    }
}

fn open_state_read_only(path: &Path) -> Result<Connection, MigrationError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(MigrationError::StateInvalid(
                "migration state is not a regular file",
            ));
        }
        Err(_) => return Err(MigrationError::StateInvalid("migration state is missing")),
    }
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| MigrationError::StateInvalid("migration state cannot be opened"))
}

fn validate_state_database(connection: &Connection) -> Result<(), MigrationError> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| MigrationError::StateInvalid("migration state version unavailable"))?;
    if version != MIGRATION_STATE_SCHEMA_VERSION {
        return Err(MigrationError::StateInvalid(
            "migration state schema version is not 1",
        ));
    }
    let quick: String = connection
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|_| MigrationError::StateInvalid("migration state integrity unavailable"))?;
    if quick != "ok" {
        return Err(MigrationError::StateInvalid(
            "migration state integrity check failed",
        ));
    }
    let has_foreign_key_violation = {
        let mut statement = connection
            .prepare("PRAGMA foreign_key_check")
            .map_err(|_| MigrationError::StateInvalid("migration state link check failed"))?;
        let mut rows = statement
            .query([])
            .map_err(|_| MigrationError::StateInvalid("migration state link check failed"))?;
        rows.next()
            .map_err(|_| MigrationError::StateInvalid("migration state link check failed"))?
            .is_some()
    };
    if has_foreign_key_violation {
        return Err(MigrationError::StateInvalid(
            "migration state link check failed",
        ));
    }
    let mut expected_objects = vec![
        ("table", "agenturm_v2_migration_state"),
        ("table", "agenturm_v2_migration_transitions"),
    ];
    expected_objects.sort();
    let mut statement = connection
        .prepare(
            "SELECT type, name FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%' AND type IN ('table', 'index', 'view', 'trigger')
             ORDER BY type, name",
        )
        .map_err(|_| MigrationError::StateInvalid("migration state shape unavailable"))?;
    let objects = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|_| MigrationError::StateInvalid("migration state shape unavailable"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| MigrationError::StateInvalid("migration state shape unavailable"))?;
    if objects
        != expected_objects
            .into_iter()
            .map(|(kind, name)| (kind.to_owned(), name.to_owned()))
            .collect::<Vec<_>>()
    {
        return Err(MigrationError::StateInvalid(
            "migration state schema has unexpected objects",
        ));
    }
    validate_state_columns(connection)?;
    let state_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v2_migration_state",
            [],
            |row| row.get(0),
        )
        .map_err(|_| MigrationError::StateInvalid("migration state row unavailable"))?;
    if state_count != 1 {
        return Err(MigrationError::StateInvalid(
            "migration state must have exactly one row",
        ));
    }
    let progress_length: i64 = connection
        .query_row(
            "SELECT length(CAST(progress_json AS BLOB))
             FROM agenturm_v2_migration_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| MigrationError::StateInvalid("migration progress unavailable"))?;
    if !(0..=MAX_STATE_PROGRESS_BYTES as i64).contains(&progress_length) {
        return Err(MigrationError::StateInvalid(
            "migration progress exceeds the supported bound",
        ));
    }
    let state = read_state_from_connection(connection)?;
    let transitions: (i64, Option<i64>, Option<i64>) = connection
        .query_row(
            "SELECT COUNT(*), MIN(sequence), MAX(sequence)
             FROM agenturm_v2_migration_transitions",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| MigrationError::StateInvalid("migration transitions unavailable"))?;
    let expected_sequence = i64::try_from(state.sequence)
        .map_err(|_| MigrationError::StateInvalid("migration sequence out of range"))?;
    if transitions != (expected_sequence, Some(1), Some(expected_sequence)) {
        return Err(MigrationError::StateInvalid(
            "migration transitions are not contiguous",
        ));
    }
    let bad_transitions: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v2_migration_transitions
             WHERE length(CAST(progress_json AS BLOB)) > ?1
                OR progress_json = ''
                OR json_valid(progress_json) = 0
                OR source_schema_version != ?2
                OR source_schema_sha256 != ?3
                OR source_snapshot_sha256 != ?4
                OR phase NOT IN ('pending','copying','verifying','ready','failed')
                OR ((phase = 'failed') != (failed_from IS NOT NULL AND failure_code IS NOT NULL))
                OR (failed_from IS NOT NULL AND failed_from NOT IN ('pending','copying','verifying','ready'))
                OR (failure_code IS NOT NULL AND (length(failure_code) < 1 OR length(failure_code) > 64))",
            params![
                MAX_STATE_PROGRESS_BYTES as i64,
                state.source.schema_version,
                &state.source.schema_sha256,
                &state.source.snapshot_sha256,
            ],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|_| MigrationError::StateInvalid("migration transitions are invalid"))?;
    if bad_transitions != 0 {
        return Err(MigrationError::StateInvalid(
            "migration transitions do not match the state identity",
        ));
    }
    validate_transition_history(connection, &state)
}

fn validate_state_columns(connection: &Connection) -> Result<(), MigrationError> {
    let expected = [
        (
            "agenturm_v2_migration_state",
            vec![
                ("singleton", "INTEGER", 1, 1),
                ("schema_version", "INTEGER", 1, 0),
                ("sequence", "INTEGER", 1, 0),
                ("phase", "TEXT", 1, 0),
                ("progress_json", "TEXT", 1, 0),
                ("source_schema_version", "INTEGER", 1, 0),
                ("source_schema_sha256", "TEXT", 1, 0),
                ("source_snapshot_sha256", "TEXT", 1, 0),
                ("updated_at_unix_ns", "INTEGER", 1, 0),
                ("failed_from", "TEXT", 0, 0),
                ("failure_code", "TEXT", 0, 0),
            ],
        ),
        (
            "agenturm_v2_migration_transitions",
            vec![
                ("sequence", "INTEGER", 1, 1),
                ("phase", "TEXT", 1, 0),
                ("progress_json", "TEXT", 1, 0),
                ("source_schema_version", "INTEGER", 1, 0),
                ("source_schema_sha256", "TEXT", 1, 0),
                ("source_snapshot_sha256", "TEXT", 1, 0),
                ("recorded_at_unix_ns", "INTEGER", 1, 0),
                ("failed_from", "TEXT", 0, 0),
                ("failure_code", "TEXT", 0, 0),
            ],
        ),
    ];
    for (table, expected_columns) in expected {
        let mut statement = connection
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|_| MigrationError::StateInvalid("migration state columns unavailable"))?;
        let columns = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(|_| MigrationError::StateInvalid("migration state columns unavailable"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| MigrationError::StateInvalid("migration state columns unavailable"))?;
        let expected_columns = expected_columns
            .into_iter()
            .map(|(name, kind, not_null, primary_key)| {
                (name.to_owned(), kind.to_owned(), not_null, primary_key)
            })
            .collect::<Vec<_>>();
        if columns != expected_columns {
            return Err(MigrationError::StateInvalid(
                "migration state columns are not recognized",
            ));
        }
    }
    Ok(())
}

fn read_state_from_connection(connection: &Connection) -> Result<MigrationState, MigrationError> {
    let row = connection
        .query_row(
            "SELECT schema_version, sequence, phase, progress_json,
                    source_schema_version, source_schema_sha256, source_snapshot_sha256,
                    updated_at_unix_ns, failed_from, failure_code
             FROM agenturm_v2_migration_state WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .map_err(|_| MigrationError::StateInvalid("migration state row unavailable"))?;
    let (
        schema_version,
        sequence,
        phase,
        progress_json,
        source_version,
        schema_sha,
        snapshot_sha,
        updated_at,
        failed_from,
        failure_code,
    ) = row;
    if schema_version != MIGRATION_STATE_SCHEMA_VERSION {
        return Err(MigrationError::StateInvalid(
            "migration state row schema version is not 1",
        ));
    }
    let sequence = u64::try_from(sequence)
        .ok()
        .filter(|value| *value >= 1)
        .ok_or(MigrationError::StateInvalid(
            "migration sequence out of range",
        ))?;
    let phase = MigrationPhase::parse(&phase).ok_or(MigrationError::StateInvalid(
        "migration phase is not recognized",
    ))?;
    let progress = decode_progress(&progress_json)?;
    let source = SourceIdentity {
        schema_version: source_version,
        schema_sha256: schema_sha,
        snapshot_sha256: snapshot_sha,
    };
    validate_source_identity(&source)
        .map_err(|_| MigrationError::StateInvalid("migration source identity is invalid"))?;
    let updated_at_unix_ns = u64::try_from(updated_at)
        .map_err(|_| MigrationError::StateInvalid("migration timestamp out of range"))?;
    let failed_from = failed_from
        .as_deref()
        .map(|value| {
            MigrationPhase::parse(value).ok_or(MigrationError::StateInvalid(
                "migration failed_from phase is not recognized",
            ))
        })
        .transpose()?;
    validate_failed_fields(phase, failed_from, failure_code.as_deref())?;
    validate_progress(&progress)?;
    if phase == MigrationPhase::Failed {
        validate_phase_progress(
            failed_from.ok_or(MigrationError::StateInvalid(
                "failed state lacks failed_from",
            ))?,
            &progress,
        )?;
    } else {
        validate_phase_progress(phase, &progress)?;
    }
    Ok(MigrationState {
        state_schema_version: MIGRATION_STATE_SCHEMA_VERSION,
        sequence,
        phase,
        progress,
        source,
        updated_at_unix_ns,
        failed_from,
        failure_code,
    })
}

fn transitions_from_connection(
    connection: &Connection,
    limit: usize,
) -> Result<Vec<MigrationTransition>, MigrationError> {
    let mut statement = connection
        .prepare(
            "SELECT sequence, phase, progress_json, source_schema_version,
                    source_schema_sha256, source_snapshot_sha256,
                    recorded_at_unix_ns, failed_from, failure_code
             FROM agenturm_v2_migration_transitions
             ORDER BY sequence DESC LIMIT ?1",
        )
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be queried"))?;
    let mut rows = statement
        .query([limit as i64])
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be queried"))?;
    let mut transitions = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be read"))?
    {
        transitions.push(transition_from_row(row)?);
    }
    Ok(transitions)
}

fn transition_from_row(row: &rusqlite::Row<'_>) -> Result<MigrationTransition, MigrationError> {
    let sequence = row
        .get::<_, i64>(0)
        .map_err(|_| MigrationError::StateInvalid("migration transition sequence unavailable"))?;
    let sequence = u64::try_from(sequence)
        .ok()
        .filter(|value| *value >= 1)
        .ok_or(MigrationError::StateInvalid(
            "migration transition sequence invalid",
        ))?;
    let phase_text = row
        .get::<_, String>(1)
        .map_err(|_| MigrationError::StateInvalid("migration transition phase unavailable"))?;
    let phase = MigrationPhase::parse(&phase_text).ok_or(MigrationError::StateInvalid(
        "migration transition phase invalid",
    ))?;
    let progress_json = row
        .get::<_, String>(2)
        .map_err(|_| MigrationError::StateInvalid("migration transition progress unavailable"))?;
    let progress = decode_progress(&progress_json)?;
    let source_version = row
        .get::<_, i64>(3)
        .map_err(|_| MigrationError::StateInvalid("migration transition source unavailable"))?;
    let schema_sha = row
        .get::<_, String>(4)
        .map_err(|_| MigrationError::StateInvalid("migration transition source unavailable"))?;
    let snapshot_sha = row
        .get::<_, String>(5)
        .map_err(|_| MigrationError::StateInvalid("migration transition source unavailable"))?;
    let source = SourceIdentity {
        schema_version: source_version,
        schema_sha256: schema_sha,
        snapshot_sha256: snapshot_sha,
    };
    validate_source_identity(&source)
        .map_err(|_| MigrationError::StateInvalid("migration transition source invalid"))?;
    let recorded = row
        .get::<_, i64>(6)
        .map_err(|_| MigrationError::StateInvalid("migration transition timestamp unavailable"))?;
    let recorded_at_unix_ns = u64::try_from(recorded)
        .map_err(|_| MigrationError::StateInvalid("migration transition timestamp invalid"))?;
    let failed_from_text = row
        .get::<_, Option<String>>(7)
        .map_err(|_| MigrationError::StateInvalid("migration transition failure unavailable"))?;
    let failed_from = failed_from_text
        .as_deref()
        .map(|value| {
            MigrationPhase::parse(value).ok_or(MigrationError::StateInvalid(
                "migration transition failed_from invalid",
            ))
        })
        .transpose()?;
    let failure_code = row
        .get::<_, Option<String>>(8)
        .map_err(|_| MigrationError::StateInvalid("migration transition failure unavailable"))?;
    validate_failed_fields(phase, failed_from, failure_code.as_deref())?;
    validate_progress(&progress)?;
    if phase == MigrationPhase::Failed {
        validate_phase_progress(
            failed_from.ok_or(MigrationError::StateInvalid(
                "failed transition lacks failed_from",
            ))?,
            &progress,
        )?;
    } else {
        validate_phase_progress(phase, &progress)?;
    }
    Ok(MigrationTransition {
        sequence,
        phase,
        progress,
        source,
        recorded_at_unix_ns,
        failed_from,
        failure_code,
    })
}

fn validate_transition_history(
    connection: &Connection,
    state: &MigrationState,
) -> Result<(), MigrationError> {
    let mut statement = connection
        .prepare(
            "SELECT sequence, phase, progress_json, source_schema_version,
                    source_schema_sha256, source_snapshot_sha256,
                    recorded_at_unix_ns, failed_from, failure_code
             FROM agenturm_v2_migration_transitions
             ORDER BY sequence ASC",
        )
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be queried"))?;
    let mut rows = statement
        .query([])
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be queried"))?;
    let mut expected_sequence = 1u64;
    let mut previous: Option<MigrationTransition> = None;
    while let Some(row) = rows
        .next()
        .map_err(|_| MigrationError::StateInvalid("migration transitions cannot be read"))?
    {
        let transition = transition_from_row(row)?;
        if transition.sequence != expected_sequence {
            return Err(MigrationError::StateInvalid(
                "migration transitions are not contiguous",
            ));
        }
        if transition.source != state.source {
            return Err(MigrationError::StateInvalid(
                "migration transition source identity does not match the state",
            ));
        }
        match previous.as_ref() {
            None => {
                if transition.phase != MigrationPhase::Pending
                    || transition.failed_from.is_some()
                    || transition.failure_code.is_some()
                {
                    return Err(MigrationError::StateInvalid(
                        "migration history must start with a clean pending transition",
                    ));
                }
            }
            Some(prev) => {
                if transition.recorded_at_unix_ns < prev.recorded_at_unix_ns {
                    return Err(MigrationError::StateInvalid(
                        "migration transition timestamps go backwards",
                    ));
                }
                let previous_state = MigrationState {
                    state_schema_version: MIGRATION_STATE_SCHEMA_VERSION,
                    sequence: prev.sequence,
                    phase: prev.phase,
                    progress: prev.progress.clone(),
                    source: prev.source.clone(),
                    updated_at_unix_ns: prev.recorded_at_unix_ns,
                    failed_from: prev.failed_from,
                    failure_code: prev.failure_code.clone(),
                };
                validate_transition(
                    &previous_state,
                    transition.phase,
                    transition.failed_from,
                    transition.failure_code.as_deref(),
                )?;
                validate_transition_progress(prev, &transition)?;
            }
        }
        previous = Some(transition);
        expected_sequence =
            expected_sequence
                .checked_add(1)
                .ok_or(MigrationError::StateInvalid(
                    "migration transition sequence overflow",
                ))?;
    }
    let latest = previous.ok_or(MigrationError::StateInvalid(
        "migration transitions are missing",
    ))?;
    if latest.sequence != state.sequence
        || latest.phase != state.phase
        || latest.progress != state.progress
        || latest.source != state.source
        || latest.recorded_at_unix_ns != state.updated_at_unix_ns
        || latest.failed_from != state.failed_from
        || latest.failure_code != state.failure_code
    {
        return Err(MigrationError::StateInvalid(
            "migration state does not match its latest transition",
        ));
    }
    Ok(())
}

fn validate_transition_progress(
    previous: &MigrationTransition,
    next: &MigrationTransition,
) -> Result<(), MigrationError> {
    if next.phase != previous.phase {
        if next.progress != previous.progress {
            return Err(MigrationError::StateInvalid(
                "migration phase change altered committed progress",
            ));
        }
        return Ok(());
    }
    match next.phase {
        MigrationPhase::Copying => {
            if next.progress.tables_total != previous.progress.tables_total
                || next.progress.tables_copied < previous.progress.tables_copied
                || next.progress.rows_copied < previous.progress.rows_copied
            {
                return Err(MigrationError::StateInvalid(
                    "migration copy progress is not monotonic",
                ));
            }
            if next.progress.tables_copied == previous.progress.tables_copied {
                if next.progress.rows_copied <= previous.progress.rows_copied
                    || next.progress.current_table != previous.progress.current_table
                    || next.progress.current_table_rows <= previous.progress.current_table_rows
                {
                    return Err(MigrationError::StateInvalid(
                        "migration copy batch progress is not monotonic",
                    ));
                }
            } else {
                if next.progress.tables_copied > previous.progress.tables_copied + 1
                    || next.progress.current_table == previous.progress.current_table
                    || next.progress.current_table_rows != 0
                    || next.progress.copy_cursor.is_some()
                {
                    return Err(MigrationError::StateInvalid(
                        "migration copy table completion skipped or corrupted progress",
                    ));
                }
            }
        }
        MigrationPhase::Verifying => {
            if next.progress.tables_total != previous.progress.tables_total
                || next.progress.tables_copied != previous.progress.tables_copied
                || next.progress.rows_copied != previous.progress.rows_copied
                || next.progress.current_table != previous.progress.current_table
                || next.progress.current_table_rows != previous.progress.current_table_rows
                || next.progress.copy_cursor != previous.progress.copy_cursor
                || next.progress.tables_verified <= previous.progress.tables_verified
                || next.progress.tables_verified > previous.progress.tables_verified + 1
                || next.progress.rows_verified < previous.progress.rows_verified
            {
                return Err(MigrationError::StateInvalid(
                    "migration verification progress is not monotonic",
                ));
            }
        }
        _ => {
            return Err(MigrationError::StateInvalid(
                "migration repeated a phase without a progress update",
            ));
        }
    }
    Ok(())
}

fn validate_transition(
    current: &MigrationState,
    next: MigrationPhase,
    failed_from: Option<MigrationPhase>,
    failure_code: Option<&str>,
) -> Result<(), MigrationError> {
    validate_failed_fields(next, failed_from, failure_code)?;
    match next {
        MigrationPhase::Failed => {
            if current.phase == MigrationPhase::Failed || failed_from != Some(current.phase) {
                return Err(MigrationError::StateInvalid(
                    "migration failed transition does not follow its prior phase",
                ));
            }
        }
        _ => {
            if failed_from.is_some() || failure_code.is_some() {
                return Err(MigrationError::StateInvalid(
                    "migration non-failed transition has failure fields",
                ));
            }
            match (current.phase, next) {
                (MigrationPhase::Failed, target) => {
                    if current.failed_from != Some(target) {
                        return Err(MigrationError::StateInvalid(
                            "migration resume transition does not match failed_from",
                        ));
                    }
                }
                (MigrationPhase::Pending, MigrationPhase::Copying)
                | (MigrationPhase::Copying, MigrationPhase::Copying)
                | (MigrationPhase::Copying, MigrationPhase::Verifying)
                | (MigrationPhase::Verifying, MigrationPhase::Verifying)
                | (MigrationPhase::Verifying, MigrationPhase::Ready) => {}
                _ => {
                    return Err(MigrationError::StateInvalid(
                        "migration phase transition is not allowed",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_failed_fields(
    phase: MigrationPhase,
    failed_from: Option<MigrationPhase>,
    failure_code: Option<&str>,
) -> Result<(), MigrationError> {
    if phase == MigrationPhase::Failed {
        let from = failed_from.ok_or(MigrationError::StateInvalid(
            "failed state needs failed_from",
        ))?;
        if from == MigrationPhase::Failed {
            return Err(MigrationError::StateInvalid("failed_from cannot be failed"));
        }
        let code = failure_code.ok_or(MigrationError::StateInvalid(
            "failed state needs a failure code",
        ))?;
        validate_failure_code(code)?;
    } else if failed_from.is_some() || failure_code.is_some() {
        return Err(MigrationError::StateInvalid(
            "non-failed state cannot carry failure fields",
        ));
    }
    Ok(())
}

fn validate_failure_code(code: &str) -> Result<(), MigrationError> {
    if code.is_empty()
        || code.len() > MAX_FAILURE_CODE_BYTES
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(MigrationError::StateInvalid("failure code is invalid"));
    }
    Ok(())
}

fn encode_progress(progress: &MigrationProgress) -> Result<String, MigrationError> {
    validate_progress(progress)?;
    let encoded = serde_json::to_string(progress)
        .map_err(|_| MigrationError::StateInvalid("migration progress serialization failed"))?;
    if encoded.len() > MAX_STATE_PROGRESS_BYTES {
        return Err(MigrationError::StateInvalid(
            "migration progress exceeds the supported bound",
        ));
    }
    Ok(encoded)
}

fn decode_progress(encoded: &str) -> Result<MigrationProgress, MigrationError> {
    if encoded.is_empty() || encoded.len() > MAX_STATE_PROGRESS_BYTES {
        return Err(MigrationError::StateInvalid(
            "migration progress length is invalid",
        ));
    }
    let progress: MigrationProgress = serde_json::from_str(encoded)
        .map_err(|_| MigrationError::StateInvalid("migration progress JSON is invalid"))?;
    validate_progress(&progress)?;
    Ok(progress)
}

fn validate_progress(progress: &MigrationProgress) -> Result<(), MigrationError> {
    let max_rows = i64::MAX as u64;
    if progress.tables_total > MAX_TABLES
        || progress.tables_copied > progress.tables_total
        || progress.tables_verified > progress.tables_total
        || progress.rows_copied > max_rows
        || progress.current_table_rows > progress.rows_copied
        || progress.rows_verified > progress.rows_copied
    {
        return Err(MigrationError::StateInvalid(
            "migration progress counters are invalid",
        ));
    }
    if progress.tables_copied < progress.tables_total {
        let name = progress
            .current_table
            .as_deref()
            .ok_or(MigrationError::StateInvalid(
                "migration progress is missing its current table",
            ))?;
        validate_table_name(name)?;
        let has_cursor = progress.copy_cursor.is_some();
        if has_cursor != (progress.current_table_rows > 0) {
            return Err(MigrationError::StateInvalid(
                "migration progress cursor does not match current table rows",
            ));
        }
        if let Some(cursor) = &progress.copy_cursor {
            validate_cursor(cursor)?;
        }
    } else if progress.current_table.is_some()
        || progress.copy_cursor.is_some()
        || progress.current_table_rows != 0
    {
        return Err(MigrationError::StateInvalid(
            "migration progress has table cursor after all tables copied",
        ));
    }
    Ok(())
}

fn validate_cursor(cursor: &[CursorValue]) -> Result<(), MigrationError> {
    if cursor.is_empty() || cursor.len() > MAX_CURSOR_VALUES {
        return Err(MigrationError::StateInvalid(
            "migration copy cursor length is invalid",
        ));
    }
    for value in cursor {
        match value {
            CursorValue::Null | CursorValue::Integer(_) | CursorValue::RealBits(_) => {}
            CursorValue::Text(text) => {
                if text.len() > MAX_CURSOR_TEXT_BYTES {
                    return Err(MigrationError::StateInvalid(
                        "migration copy cursor text is too long",
                    ));
                }
            }
            CursorValue::BlobHex(hex) => {
                if hex.len() > MAX_CURSOR_BLOB_HEX_BYTES
                    || hex.len() % 2 != 0
                    || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(MigrationError::StateInvalid(
                        "migration copy cursor blob is invalid",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_table_name(name: &str) -> Result<(), MigrationError> {
    if name.is_empty() || name.len() > MAX_TABLE_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(MigrationError::StateInvalid(
            "migration progress table name is invalid",
        ));
    }
    Ok(())
}

fn validate_phase_progress(
    phase: MigrationPhase,
    progress: &MigrationProgress,
) -> Result<(), MigrationError> {
    match phase {
        MigrationPhase::Pending => {
            if progress.tables_copied != 0
                || progress.rows_copied != 0
                || progress.current_table_rows != 0
                || progress.copy_cursor.is_some()
                || progress.tables_verified != 0
                || progress.rows_verified != 0
            {
                return Err(MigrationError::StateInvalid(
                    "pending migration has unexpected progress",
                ));
            }
        }
        MigrationPhase::Copying => {
            if progress.tables_verified != 0 || progress.rows_verified != 0 {
                return Err(MigrationError::StateInvalid(
                    "copying migration has verification progress",
                ));
            }
        }
        MigrationPhase::Verifying => {
            if progress.tables_copied != progress.tables_total
                || progress.current_table.is_some()
                || progress.copy_cursor.is_some()
                || progress.current_table_rows != 0
            {
                return Err(MigrationError::StateInvalid(
                    "verifying migration has incomplete copy progress",
                ));
            }
        }
        MigrationPhase::Ready => {
            if progress.tables_copied != progress.tables_total
                || progress.tables_verified != progress.tables_total
                || progress.current_table.is_some()
                || progress.copy_cursor.is_some()
                || progress.current_table_rows != 0
                || progress.rows_verified != progress.rows_copied
            {
                return Err(MigrationError::StateInvalid(
                    "ready migration progress is incomplete",
                ));
            }
        }
        MigrationPhase::Failed => {}
    }
    Ok(())
}

fn validate_source_identity(source: &SourceIdentity) -> Result<(), MigrationError> {
    if source.schema_version != V2_SOURCE_SCHEMA_VERSION
        || !valid_sha256_hex(&source.schema_sha256)
        || !valid_sha256_hex(&source.snapshot_sha256)
    {
        return Err(MigrationError::StateInvalid("source identity is invalid"));
    }
    Ok(())
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn initial_progress(schema: &SchemaCatalog) -> MigrationProgress {
    MigrationProgress {
        tables_total: schema.tables.len() as u64,
        tables_copied: 0,
        rows_copied: 0,
        current_table: schema.tables.first().map(|table| table.name.clone()),
        current_table_rows: 0,
        copy_cursor: None,
        tables_verified: 0,
        rows_verified: 0,
    }
}

fn record_failure_if_needed(state_path: &Path, error: &MigrationError, interrupted: bool) {
    if interrupted {
        return;
    }
    if matches!(
        error,
        MigrationError::InvalidInput(_) | MigrationError::StateInvalid(_)
    ) {
        return;
    }
    let Ok(mut journal) = StateJournal::open_existing(state_path) else {
        return;
    };
    let Ok(current) = journal.current_state() else {
        return;
    };
    match current.phase {
        MigrationPhase::Failed => return,
        MigrationPhase::Ready if !matches!(error, MigrationError::CandidateInvalid(_)) => return,
        _ => {}
    }
    let failed_from = current.phase;
    let code = failure_code(error);
    let _ = journal.append(
        MigrationPhase::Failed,
        current.progress,
        Some(failed_from),
        Some(code),
    );
}

fn failure_code(error: &MigrationError) -> &'static str {
    match error {
        MigrationError::InvalidInput(_) => "invalid_input",
        MigrationError::SourceInvalid(_) => "source_invalid",
        MigrationError::UnsupportedSourceSchema(_) => "unsupported_source_schema",
        MigrationError::SourceChanged => "source_changed",
        MigrationError::SourceBusy(_) => "source_busy",
        MigrationError::StateInvalid(_) => "state_invalid",
        MigrationError::CandidateInvalid(_) => "candidate_invalid",
        MigrationError::Io(_) | MigrationError::Sqlite(_) | MigrationError::Serialization(_) => {
            "io_error"
        }
        MigrationError::InjectedFailure => "injected_failure",
    }
}

// ---------------------------------------------------------------------------
// Source snapshot and schema inspection
// ---------------------------------------------------------------------------

struct SnapshotDir {
    path: PathBuf,
}

impl Drop for SnapshotDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SourceSnapshot {
    _dir: SnapshotDir,
    connection: Connection,
    schema: SchemaCatalog,
    logical: LogicalSnapshot,
    identity: SourceIdentity,
    application_id: i64,
    encoding: String,
    auto_increment: Vec<(String, i64)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SchemaObject {
    kind: String,
    name: String,
    table: String,
    sql: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TableSpec {
    name: String,
    columns: Vec<String>,
    without_rowid: bool,
    pk_indices: Vec<usize>,
}

#[derive(Clone, Debug)]
struct SchemaCatalog {
    objects: Vec<SchemaObject>,
    tables: Vec<TableSpec>,
    application_id: i64,
    encoding: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TableDigest {
    rows: u64,
    digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LogicalSnapshot {
    schema_sha256: String,
    schema_shape_sha256: String,
    tables: BTreeMap<String, TableDigest>,
    snapshot_sha256: String,
}

fn capture_source_snapshot(source: &Path) -> Result<SourceSnapshot, MigrationError> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|_| MigrationError::SourceInvalid("source path cannot be inspected"))?;
    if !metadata.is_file() {
        return Err(MigrationError::SourceInvalid(
            "source path is not a regular file",
        ));
    }
    let source = fs::canonicalize(source)
        .map_err(|_| MigrationError::SourceInvalid("source path identity is unavailable"))?;
    let snapshot_dir = create_snapshot_dir()?;
    let snapshot_db = snapshot_dir.path.join("source.sqlite");
    capture_consistent_source_snapshot(&source, &snapshot_db)?;
    let connection = Connection::open_with_flags(
        &snapshot_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| MigrationError::SourceInvalid("source snapshot cannot be opened"))?;
    connection
        .busy_timeout(Duration::from_millis(0))
        .map_err(|_| MigrationError::SourceInvalid("source snapshot busy timeout failed"))?;
    // The snapshot is private; normalize it to a standalone rollback-journal
    // file so later reads do not depend on private WAL/SHM sidecars.
    let _: String = connection
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source snapshot journal unavailable"))?;
    validate_source_database(&connection)?;
    let schema_version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source schema version unavailable"))?;
    if schema_version != V2_SOURCE_SCHEMA_VERSION {
        return Err(MigrationError::UnsupportedSourceSchema(schema_version));
    }
    let schema = capture_schema_catalog(&connection)?;
    let logical = logical_snapshot(&connection)
        .map_err(|_| MigrationError::SourceInvalid("source snapshot contents failed"))?;
    let auto_increment = read_auto_increment_rows(&connection)?;
    let identity = SourceIdentity {
        schema_version,
        schema_sha256: logical.schema_sha256.clone(),
        snapshot_sha256: logical.snapshot_sha256.clone(),
    };
    let application_id = schema.application_id;
    let encoding = schema.encoding.clone();
    Ok(SourceSnapshot {
        _dir: snapshot_dir,
        connection,
        schema,
        logical,
        identity,
        application_id,
        encoding,
        auto_increment,
    })
}

fn create_snapshot_dir() -> Result<SnapshotDir, MigrationError> {
    // SQLite's snapshot open uses SQLITE_OPEN_NOFOLLOW, which resolves every
    // path component with lstat and rejects symlinks. Canonicalize the temporary
    // base so platform symlinks such as macOS /var -> /private/var do not
    // invalidate the snapshot path.
    let base = fs::canonicalize(std::env::temp_dir()).map_err(MigrationError::Io)?;
    for _ in 0..64 {
        let sequence = SNAPSHOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = base.join(format!(
            "agenturm-v2-c01-snapshot-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        #[cfg(unix)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        #[cfg(unix)]
        match builder.create(&path) {
            Ok(()) => return Ok(SnapshotDir { path }),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(MigrationError::Io(error)),
        }
        #[cfg(not(unix))]
        match fs::create_dir(&path) {
            Ok(()) => return Ok(SnapshotDir { path }),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(MigrationError::Io(error)),
        }
    }
    Err(MigrationError::Io(io::Error::new(
        ErrorKind::AlreadyExists,
        "snapshot directory could not be allocated",
    )))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourceJournalMode {
    Rollback,
    Wal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileStamp {
    len: u64,
    modified_ns: Option<u128>,
    dev: u64,
    ino: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SourceStamps {
    main: Option<FileStamp>,
    wal: Option<FileStamp>,
    journal: Option<FileStamp>,
    shm: Option<FileStamp>,
}

fn file_stamp(metadata: &fs::Metadata) -> FileStamp {
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos());
    #[cfg(unix)]
    {
        FileStamp {
            len: metadata.len(),
            modified_ns,
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }
    #[cfg(not(unix))]
    {
        FileStamp {
            len: metadata.len(),
            modified_ns,
            dev: 0,
            ino: 0,
        }
    }
}

fn optional_sidecar_stamp(path: &Path) -> Result<Option<FileStamp>, MigrationError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(MigrationError::SourceInvalid(
                    "source sidecar is not a regular file",
                ));
            }
            Ok(Some(file_stamp(&metadata)))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(MigrationError::SourceInvalid(
            "source sidecar cannot be inspected",
        )),
    }
}

fn capture_source_stamps(source: &Path) -> Result<SourceStamps, MigrationError> {
    Ok(SourceStamps {
        main: optional_sidecar_stamp(source)?,
        wal: optional_sidecar_stamp(&suffixed(source, "-wal"))?,
        journal: optional_sidecar_stamp(&suffixed(source, "-journal"))?,
        shm: optional_sidecar_stamp(&suffixed(source, "-shm"))?,
    })
}

fn source_journal_mode(source: &Path) -> Result<SourceJournalMode, MigrationError> {
    let mut file = File::open(source)
        .map_err(|_| MigrationError::SourceInvalid("source header cannot be opened"))?;
    let mut header = [0u8; 100];
    file.read_exact(&mut header).map_err(|error| {
        if error.kind() == ErrorKind::UnexpectedEof {
            MigrationError::SourceInvalid("source file is not a SQLite database")
        } else {
            MigrationError::SourceInvalid("source header cannot be read")
        }
    })?;
    if &header[..16] != b"SQLite format 3\0" {
        return Err(MigrationError::SourceInvalid(
            "source file is not a SQLite database",
        ));
    }
    match (header[18], header[19]) {
        (2, _) | (_, 2) => Ok(SourceJournalMode::Wal),
        (1, _) | (_, 1) => Ok(SourceJournalMode::Rollback),
        _ => Err(MigrationError::SourceInvalid(
            "source journal mode is not recognized",
        )),
    }
}

fn sidecar_exists(source: &Path, suffix: &str) -> Result<bool, MigrationError> {
    match fs::symlink_metadata(suffixed(source, suffix)) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(MigrationError::SourceInvalid(
            "source sidecar is not a regular file",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(MigrationError::SourceInvalid(
            "source sidecar cannot be inspected",
        )),
    }
}

fn capture_consistent_source_snapshot(
    source: &Path,
    snapshot_db: &Path,
) -> Result<(), MigrationError> {
    for _ in 0..SNAPSHOT_ATTEMPTS {
        remove_snapshot_artifacts(snapshot_db);
        if capture_source_once(source, snapshot_db)? {
            return Ok(());
        }
    }
    Err(MigrationError::SourceBusy(
        "source changed while taking a consistent snapshot",
    ))
}

fn capture_source_once(source: &Path, snapshot_db: &Path) -> Result<bool, MigrationError> {
    let mode = source_journal_mode(source)?;
    let wal_exists = sidecar_exists(source, "-wal")?;
    let shm_exists = sidecar_exists(source, "-shm")?;
    let journal_exists = sidecar_exists(source, "-journal")?;
    match mode {
        SourceJournalMode::Rollback => {
            backup_read_only_source(source, snapshot_db, false)?;
            Ok(true)
        }
        SourceJournalMode::Wal => {
            if !wal_exists && !shm_exists && !journal_exists {
                quiescent_wal_private_copy(source, snapshot_db)
            } else if shm_exists {
                // A live SHM can change concurrently. Never fall back to a
                // byte copy; fail closed on SQLite snapshot errors.
                backup_read_only_source(source, snapshot_db, true)?;
                Ok(true)
            } else {
                private_wal_copy(source, snapshot_db)
            }
        }
    }
}

fn remove_snapshot_artifacts(snapshot_db: &Path) {
    for suffix in ["", "-wal", "-journal", "-shm"] {
        let _ = remove_file_if_exists(&suffixed(snapshot_db, suffix));
    }
}

fn copy_file_private(source: &Path, destination: &Path) -> Result<(), MigrationError> {
    let _ = remove_file_if_exists(destination);
    let mut input = File::open(source).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            MigrationError::SourceInvalid("source file is missing")
        } else {
            MigrationError::SourceInvalid("source file cannot be opened")
        }
    })?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut output = options.open(destination).map_err(MigrationError::Io)?;
    let mut buffer = vec![0u8; SNAPSHOT_CHUNK_BYTES];
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|_| MigrationError::SourceInvalid("source snapshot read failed"))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(MigrationError::Io)?;
    }
    output.flush().map_err(MigrationError::Io)?;
    Ok(())
}

fn quiescent_wal_private_copy(source: &Path, snapshot_db: &Path) -> Result<bool, MigrationError> {
    let before = capture_source_stamps(source)?;
    if before.main.is_none()
        || before.wal.is_some()
        || before.shm.is_some()
        || before.journal.is_some()
    {
        return Ok(false);
    }
    copy_file_private(source, snapshot_db)?;
    let after = capture_source_stamps(source)?;
    Ok(after == before && source_journal_mode(source)? == SourceJournalMode::Wal)
}

fn private_wal_copy(source: &Path, snapshot_db: &Path) -> Result<bool, MigrationError> {
    let before = capture_source_stamps(source)?;
    if before.main.is_none() {
        return Err(MigrationError::SourceInvalid("source database is missing"));
    }
    if before.wal.is_none() {
        return Ok(false);
    }
    // Byte-copy is restricted to a verified quiescent WAL database with a WAL
    // file and no SHM/journal/active writer sidecar. Live-SHM errors fail closed.
    if before.shm.is_some() || before.journal.is_some() {
        return Err(MigrationError::SourceInvalid(
            "live WAL sidecars prevent a safe private snapshot",
        ));
    }
    copy_file_private(source, snapshot_db)?;
    copy_file_private(&suffixed(source, "-wal"), &suffixed(snapshot_db, "-wal"))?;
    let after = capture_source_stamps(source)?;
    if after.shm.is_some() || after.journal.is_some() {
        return Ok(false);
    }
    Ok(after == before && source_journal_mode(source)? == SourceJournalMode::Wal)
}

fn sqlite_read_only_uri(source: &Path) -> String {
    #[cfg(unix)]
    let bytes = source.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let path_text = source.to_string_lossy();
    #[cfg(not(unix))]
    let bytes = path_text.as_bytes();
    let mut uri = String::from("file:");
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            uri.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("?mode=ro&readonly_shm=1");
    uri
}

fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn backup_error(error: &rusqlite::Error) -> MigrationError {
    if is_sqlite_busy(error) {
        MigrationError::SourceBusy("source remained busy during snapshot")
    } else {
        MigrationError::SourceInvalid("source snapshot failed")
    }
}

fn backup_read_only_source(
    source: &Path,
    snapshot_db: &Path,
    readonly_shm: bool,
) -> Result<(), MigrationError> {
    let _ = remove_file_if_exists(snapshot_db);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = remove_file_if_exists(&suffixed(snapshot_db, suffix));
    }
    let file = create_private_file(snapshot_db).map_err(MigrationError::Io)?;
    drop(file);
    let mut destination = Connection::open_with_flags(
        snapshot_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| MigrationError::Io(io::Error::other("snapshot destination cannot be opened")))?;
    destination
        .busy_timeout(Duration::from_millis(0))
        .map_err(|_| MigrationError::Io(io::Error::other("snapshot busy timeout failed")))?;

    let source_connection = if readonly_shm {
        let uri = sqlite_read_only_uri(source);
        Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    } else {
        Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
    }
    .map_err(|_| MigrationError::SourceInvalid("source snapshot connection failed"))?;
    source_connection
        .busy_timeout(Duration::from_millis(0))
        .map_err(|_| MigrationError::SourceInvalid("source snapshot busy timeout failed"))?;
    let deadline = Instant::now() + BACKUP_BUSY_WAIT;
    let transaction = source_connection
        .unchecked_transaction()
        .map_err(|error| backup_error(&error))?;
    loop {
        match transaction.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(())) {
            Ok(()) => break,
            Err(error) if is_sqlite_busy(&error) => {
                if Instant::now() >= deadline {
                    return Err(MigrationError::SourceBusy(
                        "source remained busy during snapshot",
                    ));
                }
                std::thread::sleep(BACKUP_RETRY_DELAY);
            }
            Err(error) => return Err(backup_error(&error)),
        }
    }
    {
        let backup =
            Backup::new(&transaction, &mut destination).map_err(|error| backup_error(&error))?;
        loop {
            match backup.step(PAGES_PER_STEP) {
                Ok(StepResult::Done) => break,
                Ok(StepResult::More) => {}
                Ok(StepResult::Busy | StepResult::Locked) => {
                    if Instant::now() >= deadline {
                        return Err(MigrationError::SourceBusy(
                            "source remained busy during snapshot",
                        ));
                    }
                    std::thread::sleep(BACKUP_RETRY_DELAY);
                }
                Ok(_) => {
                    return Err(MigrationError::SourceInvalid("source snapshot failed"));
                }
                Err(error) if is_sqlite_busy(&error) => {
                    if Instant::now() >= deadline {
                        return Err(MigrationError::SourceBusy(
                            "source remained busy during snapshot",
                        ));
                    }
                    std::thread::sleep(BACKUP_RETRY_DELAY);
                }
                Err(error) => return Err(backup_error(&error)),
            }
        }
    }
    transaction.commit().map_err(|error| backup_error(&error))?;
    destination
        .close()
        .map_err(|_| MigrationError::Io(io::Error::other("snapshot close failed")))?;
    Ok(())
}

fn validate_source_database(connection: &Connection) -> Result<(), MigrationError> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source schema version unavailable"))?;
    if version != V2_SOURCE_SCHEMA_VERSION {
        return Err(MigrationError::UnsupportedSourceSchema(version));
    }
    crate::validate_marked_shape_base(connection, version)
        .map_err(|_| MigrationError::SourceInvalid("source schema shape is not recognized"))?;
    let quick: String = connection
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source integrity check failed"))?;
    if quick != "ok" {
        return Err(MigrationError::SourceInvalid(
            "source integrity check failed",
        ));
    }
    let has_foreign_key_violation = {
        let mut statement = connection
            .prepare("PRAGMA foreign_key_check")
            .map_err(|_| MigrationError::SourceInvalid("source link check failed"))?;
        let mut rows = statement
            .query([])
            .map_err(|_| MigrationError::SourceInvalid("source link check failed"))?;
        rows.next()
            .map_err(|_| MigrationError::SourceInvalid("source link check failed"))?
            .is_some()
    };
    if has_foreign_key_violation {
        return Err(MigrationError::SourceInvalid("source link check failed"));
    }
    Ok(())
}

fn read_format_marker(connection: &Connection) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = 'format'",
            [],
            |row| row.get(0),
        )
        .optional()
}

fn capture_schema_catalog(connection: &Connection) -> Result<SchemaCatalog, MigrationError> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%' AND sql IS NOT NULL
               AND type IN ('table', 'index', 'view', 'trigger')
             ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1
                                WHEN 'view' THEN 2 ELSE 3 END, name",
        )
        .map_err(|_| MigrationError::SourceInvalid("source schema objects unavailable"))?;
    let objects = statement
        .query_map([], |row| {
            Ok(SchemaObject {
                kind: row.get(0)?,
                name: row.get(1)?,
                table: row.get(2)?,
                sql: row.get(3)?,
            })
        })
        .map_err(|_| MigrationError::SourceInvalid("source schema objects unavailable"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| MigrationError::SourceInvalid("source schema objects unavailable"))?;
    let mut tables = Vec::new();
    for object in &objects {
        if object.kind != "table" {
            continue;
        }
        let without_rowid = table_without_rowid(connection, &object.name)
            .map_err(|_| MigrationError::SourceInvalid("source table metadata unavailable"))?;
        let mut columns_statement = connection
            .prepare("SELECT name, pk FROM pragma_table_info(?1) ORDER BY cid")
            .map_err(|_| MigrationError::SourceInvalid("source table columns unavailable"))?;
        let columns = columns_statement
            .query_map([&object.name], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|_| MigrationError::SourceInvalid("source table columns unavailable"))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| MigrationError::SourceInvalid("source table columns unavailable"))?;
        if columns.len() > 256 {
            return Err(MigrationError::SourceInvalid(
                "source table has too many columns",
            ));
        }
        let mut pk = columns
            .iter()
            .enumerate()
            .filter(|(_, (_, key))| *key > 0)
            .map(|(index, (_, key))| (*key, index))
            .collect::<Vec<_>>();
        pk.sort();
        let pk_indices = pk.into_iter().map(|(_, index)| index).collect::<Vec<_>>();
        if without_rowid && pk_indices.is_empty() {
            return Err(MigrationError::SourceInvalid(
                "source WITHOUT ROWID table lacks a primary key",
            ));
        }
        tables.push(TableSpec {
            name: object.name.clone(),
            columns: columns.into_iter().map(|(name, _)| name).collect(),
            without_rowid,
            pk_indices,
        });
    }
    let application_id: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source application ID unavailable"))?;
    let encoding: String = connection
        .pragma_query_value(None, "encoding", |row| row.get(0))
        .map_err(|_| MigrationError::SourceInvalid("source encoding unavailable"))?;
    if encoding != "UTF-8" {
        return Err(MigrationError::SourceInvalid(
            "source encoding is not UTF-8",
        ));
    }
    Ok(SchemaCatalog {
        objects,
        tables,
        application_id,
        encoding,
    })
}

fn table_without_rowid(connection: &Connection, table: &str) -> rusqlite::Result<bool> {
    let value: Option<i64> = connection
        .query_row(
            "SELECT wr FROM pragma_table_list
             WHERE schema = 'main' AND name = ?1 AND type = 'table'",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    match value {
        Some(0) => Ok(false),
        Some(_) => Ok(true),
        None => Err(rusqlite::Error::QueryReturnedNoRows),
    }
}

fn read_auto_increment_rows(connection: &Connection) -> Result<Vec<(String, i64)>, MigrationError> {
    let exists: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='sqlite_sequence')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| MigrationError::SourceInvalid("source sequence table unavailable"))?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut statement = connection
        .prepare("SELECT name, seq FROM sqlite_sequence ORDER BY name")
        .map_err(|_| MigrationError::SourceInvalid("source sequence rows unavailable"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|_| MigrationError::SourceInvalid("source sequence rows unavailable"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| MigrationError::SourceInvalid("source sequence rows unavailable"))?;
    Ok(rows)
}

fn hash_value(hash: &mut Sha256, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => hash.update([0u8]),
        ValueRef::Integer(value) => {
            hash.update([1u8]);
            hash.update(value.to_be_bytes());
        }
        ValueRef::Real(value) => {
            hash.update([2u8]);
            hash.update(value.to_bits().to_be_bytes());
        }
        ValueRef::Text(value) => {
            hash.update([3u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
        ValueRef::Blob(value) => {
            hash.update([4u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
    }
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn schema_shape_sha256(connection: &Connection) -> rusqlite::Result<String> {
    let mut hash = Sha256::new();
    let mut statement = connection.prepare(
        "SELECT type, name, tbl_name, COALESCE(sql, '')
         FROM sqlite_schema
         ORDER BY type, name, tbl_name, COALESCE(sql, '')",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        for index in 0..4 {
            hash_value(&mut hash, row.get_ref(index)?);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn schema_sha256_with_shape(
    connection: &Connection,
    schema_shape_sha256: &str,
) -> rusqlite::Result<String> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let mut hash = Sha256::new();
    hash.update(b"agenturm-v2-migration-schema/1\0");
    hash.update(version.to_be_bytes());
    hash.update(schema_shape_sha256.as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}

fn logical_snapshot(connection: &Connection) -> rusqlite::Result<LogicalSnapshot> {
    let schema_shape_hash = schema_shape_sha256(connection)?;
    let schema_hash = schema_sha256_with_shape(connection, &schema_shape_hash)?;
    let names = {
        let mut statement = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(0))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut tables = BTreeMap::new();
    for name in names {
        let digest = table_digest(connection, &name)?;
        tables.insert(name, digest);
    }
    let mut hash = Sha256::new();
    hash.update(b"agenturm-v2-migration-source-snapshot/1\0");
    hash.update(schema_hash.as_bytes());
    for (name, digest) in &tables {
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update(digest.rows.to_be_bytes());
        hash.update(digest.digest.as_bytes());
    }
    Ok(LogicalSnapshot {
        schema_sha256: schema_hash,
        schema_shape_sha256: schema_shape_hash,
        tables,
        snapshot_sha256: format!("{:x}", hash.finalize()),
    })
}

fn table_digest(connection: &Connection, name: &str) -> rusqlite::Result<TableDigest> {
    let without_rowid = table_without_rowid(connection, name)?;
    let columns = {
        let mut statement =
            connection.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
        let mapped = statement.query_map([name], |row| row.get::<_, String>(0))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let quoted = quote_identifier(name);
    let (sql, digest_columns) = if !without_rowid {
        (
            format!("SELECT rowid, * FROM {quoted} ORDER BY rowid"),
            columns.len() + 1,
        )
    } else {
        let order = if columns.is_empty() {
            "1".to_owned()
        } else {
            (1..=columns.len())
                .map(|index| index.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        (
            format!("SELECT * FROM {quoted} ORDER BY {order}"),
            columns.len(),
        )
    };
    let mut hash = Sha256::new();
    let mut rows_count = 0u64;
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        rows_count = rows_count.saturating_add(1);
        hash.update(rows_count.to_be_bytes());
        for index in 0..digest_columns {
            hash_value(&mut hash, row.get_ref(index)?);
        }
    }
    Ok(TableDigest {
        rows: rows_count,
        digest: format!("{:x}", hash.finalize()),
    })
}

fn database_integrity_passes(connection: &Connection) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare("PRAGMA integrity_check")?;
    let mut rows = statement.query([])?;
    let mut seen = 0usize;
    let mut ok = true;
    while let Some(row) = rows.next()? {
        seen += 1;
        if seen > 1 {
            ok = false;
            break;
        }
        let value: String = row.get(0)?;
        if value != "ok" {
            ok = false;
        }
    }
    if seen != 1 {
        ok = false;
    }
    if !ok {
        return Ok(false);
    }
    let has_foreign_key_violation = connection
        .prepare("PRAGMA foreign_key_check")?
        .query([])?
        .next()?
        .is_some();
    Ok(!has_foreign_key_violation)
}

// ---------------------------------------------------------------------------
// Candidate creation, copy, finalization and verification
// ---------------------------------------------------------------------------

fn validate_paths(source: &Path, candidate: &Path) -> Result<(PathBuf, PathBuf), MigrationError> {
    let source_abs = std::path::absolute(source).map_err(MigrationError::Io)?;
    let source_meta = fs::symlink_metadata(&source_abs)
        .map_err(|_| MigrationError::SourceInvalid("source path cannot be inspected"))?;
    if !source_meta.is_file() {
        return Err(MigrationError::SourceInvalid(
            "source path is not a regular file",
        ));
    }
    let source_canon = fs::canonicalize(&source_abs)
        .map_err(|_| MigrationError::SourceInvalid("source path identity is unavailable"))?;
    let candidate_parent = candidate
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent_canon = fs::canonicalize(candidate_parent)
        .map_err(|_| MigrationError::InvalidInput("candidate parent directory is unavailable"))?;
    let candidate_name = candidate.file_name().ok_or(MigrationError::InvalidInput(
        "candidate path needs a filename",
    ))?;
    let candidate_canon = parent_canon.join(candidate_name);
    let candidate_abs = std::path::absolute(candidate).map_err(MigrationError::Io)?;
    let state_path = migration_state_path(&candidate_abs);
    if source_canon == candidate_canon || source_abs == candidate_abs {
        return Err(MigrationError::InvalidInput(
            "candidate must be separate from the source",
        ));
    }
    if state_path == source_canon || state_path == candidate_abs {
        return Err(MigrationError::InvalidInput(
            "migration state must be separate from source and candidate",
        ));
    }
    if let Ok(metadata) = fs::symlink_metadata(&candidate_abs) {
        #[cfg(unix)]
        if metadata.dev() == source_meta.dev() && metadata.ino() == source_meta.ino() {
            return Err(MigrationError::InvalidInput(
                "candidate must not share the source inode",
            ));
        }
        #[cfg(not(unix))]
        let _ = metadata;
    }
    Ok((source_canon, candidate_abs))
}

fn reject_existing_candidate(candidate: &Path) -> Result<(), MigrationError> {
    if fs::symlink_metadata(candidate).is_ok() {
        return Err(MigrationError::InvalidInput(
            "candidate path already exists without migration state",
        ));
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if fs::symlink_metadata(suffixed(candidate, suffix)).is_ok() {
            return Err(MigrationError::InvalidInput(
                "candidate sidecar already exists without migration state",
            ));
        }
    }
    Ok(())
}

fn create_candidate_from_schema(
    candidate: &Path,
    schema: &SchemaCatalog,
) -> Result<(), MigrationError> {
    let parent = candidate
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let filename = candidate
        .file_name()
        .ok_or(MigrationError::InvalidInput(
            "candidate path needs a filename",
        ))?
        .to_string_lossy()
        .into_owned();
    let mut temp_path = None;
    let mut file = None;
    for _ in 0..64 {
        let sequence = SNAPSHOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = parent.join(format!(
            ".{filename}.v2-c01-{}-{stamp}-{sequence}.tmp",
            std::process::id()
        ));
        match create_private_file(&path) {
            Ok(created) => {
                temp_path = Some(path);
                file = Some(created);
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(MigrationError::Io(error)),
        }
    }
    let temp_path = temp_path.ok_or(MigrationError::Io(io::Error::other(
        "candidate staging path could not be allocated",
    )))?;
    drop(file);
    let result = (|| -> Result<(), MigrationError> {
        let mut connection = Connection::open_with_flags(
            &temp_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| MigrationError::CandidateInvalid("candidate staging cannot be opened"))?;
        let _: String = connection
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .map_err(|_| MigrationError::CandidateInvalid("candidate journal unavailable"))?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(|_| MigrationError::CandidateInvalid("candidate sync unavailable"))?;
        connection
            .pragma_update(None, "foreign_keys", "OFF")
            .map_err(|_| MigrationError::CandidateInvalid("candidate foreign keys unavailable"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| MigrationError::CandidateInvalid("candidate schema transaction failed"))?;
        for object in schema
            .objects
            .iter()
            .filter(|object| object.kind == "table")
        {
            transaction
                .execute_batch(&object.sql)
                .map_err(|_| MigrationError::CandidateInvalid("candidate table schema failed"))?;
        }
        transaction
            .pragma_update(None, "application_id", schema.application_id)
            .map_err(|_| MigrationError::CandidateInvalid("candidate application ID failed"))?;
        transaction
            .pragma_update(None, "user_version", V2_SCHEMA_VERSION)
            .map_err(|_| MigrationError::CandidateInvalid("candidate version failed"))?;
        transaction
            .commit()
            .map_err(|_| MigrationError::CandidateInvalid("candidate schema commit failed"))?;
        connection
            .close()
            .map_err(|_| MigrationError::CandidateInvalid("candidate staging close failed"))?;
        sync_file_path(&temp_path)?;
        match fs::hard_link(&temp_path, candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return Err(MigrationError::InvalidInput(
                    "candidate path already exists without migration state",
                ));
            }
            Err(error) => return Err(MigrationError::Io(error)),
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temp_path);
    if result.is_err() {
        let _ = fs::remove_file(candidate);
    }
    result
}

fn open_candidate_read_only(path: &Path) -> Result<Connection, MigrationError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| MigrationError::CandidateInvalid("candidate database is missing"))?;
    if !metadata.is_file() {
        return Err(MigrationError::CandidateInvalid(
            "candidate database is not a regular file",
        ));
    }
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| MigrationError::CandidateInvalid("candidate database cannot be opened"))
}

fn open_candidate_read_write(path: &Path) -> Result<Connection, MigrationError> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| MigrationError::CandidateInvalid("candidate database cannot be opened"))?;
    connection
        .busy_timeout(std::time::Duration::from_millis(0))
        .map_err(|_| MigrationError::CandidateInvalid("candidate busy timeout failed"))?;
    let _: String = connection
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(|_| MigrationError::CandidateInvalid("candidate journal unavailable"))?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(|_| MigrationError::CandidateInvalid("candidate sync unavailable"))?;
    connection
        .pragma_update(None, "foreign_keys", "OFF")
        .map_err(|_| MigrationError::CandidateInvalid("candidate foreign keys unavailable"))?;
    Ok(connection)
}

fn ensure_candidate_for_copy(
    snapshot: &SourceSnapshot,
    candidate: &Path,
    progress: &MigrationProgress,
) -> Result<(), MigrationError> {
    match fs::symlink_metadata(candidate) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(MigrationError::CandidateInvalid(
                    "candidate path is not a regular file",
                ));
            }
            let connection = open_candidate_read_only(candidate)?;
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .map_err(|_| MigrationError::CandidateInvalid("candidate version unavailable"))?;
            if version != V2_SCHEMA_VERSION {
                return Err(MigrationError::CandidateInvalid(
                    "candidate schema version is not 36",
                ));
            }
            let quick: String = connection
                .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
                .map_err(|_| MigrationError::CandidateInvalid("candidate integrity unavailable"))?;
            if quick != "ok" {
                return Err(MigrationError::CandidateInvalid(
                    "candidate integrity check failed",
                ));
            }
            validate_candidate_tables(&connection, &snapshot.schema)?;
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if progress.tables_copied == 0
                && progress.rows_copied == 0
                && progress.current_table_rows == 0
                && progress.copy_cursor.is_none()
            {
                create_candidate_from_schema(candidate, &snapshot.schema)
            } else {
                Err(MigrationError::CandidateInvalid(
                    "candidate database is missing after committed progress",
                ))
            }
        }
        Err(_) => Err(MigrationError::CandidateInvalid(
            "candidate path cannot be inspected",
        )),
    }
}

fn candidate_schema_objects(connection: &Connection) -> Result<Vec<SchemaObject>, MigrationError> {
    let mut statement = connection
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%' AND sql IS NOT NULL
               AND type IN ('table', 'index', 'view', 'trigger')
             ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1
                                WHEN 'view' THEN 2 ELSE 3 END, name",
        )
        .map_err(|_| MigrationError::CandidateInvalid("candidate schema objects unavailable"))?;
    let objects = statement
        .query_map([], |row| {
            Ok(SchemaObject {
                kind: row.get(0)?,
                name: row.get(1)?,
                table: row.get(2)?,
                sql: row.get(3)?,
            })
        })
        .map_err(|_| MigrationError::CandidateInvalid("candidate schema objects unavailable"))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| MigrationError::CandidateInvalid("candidate schema objects unavailable"))?;
    Ok(objects)
}

fn validate_candidate_tables(
    connection: &Connection,
    schema: &SchemaCatalog,
) -> Result<(), MigrationError> {
    let actual = candidate_schema_objects(connection)?;
    for object in actual.iter() {
        let Some(expected) = schema
            .objects
            .iter()
            .find(|item| item.kind == object.kind && item.name == object.name)
        else {
            return Err(MigrationError::CandidateInvalid(
                "candidate schema has an unexpected object",
            ));
        };
        if expected != object {
            return Err(MigrationError::CandidateInvalid(
                "candidate schema object does not match the source",
            ));
        }
    }
    for expected in schema
        .objects
        .iter()
        .filter(|object| object.kind == "table")
    {
        if !actual
            .iter()
            .any(|object| object.kind == expected.kind && object.name == expected.name)
        {
            return Err(MigrationError::CandidateInvalid(
                "candidate schema is missing a table",
            ));
        }
    }
    Ok(())
}

fn validate_candidate_objects_exact(
    connection: &Connection,
    schema: &SchemaCatalog,
) -> Result<(), MigrationError> {
    let actual = candidate_schema_objects(connection)?;
    if actual != schema.objects {
        return Err(MigrationError::CandidateInvalid(
            "candidate schema does not match the source",
        ));
    }
    Ok(())
}

fn validate_candidate_structure(
    connection: &Connection,
    snapshot: &SourceSnapshot,
) -> Result<(), MigrationError> {
    validate_candidate_shape(connection)?;
    validate_candidate_objects_exact(connection, &snapshot.schema)?;
    let application_id: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|_| MigrationError::CandidateInvalid("candidate application ID unavailable"))?;
    if application_id != snapshot.application_id {
        return Err(MigrationError::CandidateInvalid(
            "candidate application ID does not match the source",
        ));
    }
    let encoding: String = connection
        .pragma_query_value(None, "encoding", |row| row.get(0))
        .map_err(|_| MigrationError::CandidateInvalid("candidate encoding unavailable"))?;
    if encoding != snapshot.encoding {
        return Err(MigrationError::CandidateInvalid(
            "candidate encoding does not match the source",
        ));
    }
    let candidate_schema_hash = schema_shape_sha256(connection)
        .map_err(|_| MigrationError::CandidateInvalid("candidate schema hash unavailable"))?;
    if candidate_schema_hash != snapshot.logical.schema_shape_sha256 {
        return Err(MigrationError::CandidateInvalid(
            "candidate schema hash does not match the source",
        ));
    }
    if !database_integrity_passes(connection)
        .map_err(|_| MigrationError::CandidateInvalid("candidate integrity check failed"))?
    {
        return Err(MigrationError::CandidateInvalid(
            "candidate integrity check failed",
        ));
    }
    Ok(())
}

fn validate_candidate_content(
    connection: &Connection,
    snapshot: &SourceSnapshot,
) -> Result<(), MigrationError> {
    let logical = logical_snapshot(connection)
        .map_err(|_| MigrationError::CandidateInvalid("candidate contents unavailable"))?;
    if logical.tables != snapshot.logical.tables {
        return Err(MigrationError::CandidateInvalid(
            "candidate contents do not match the source snapshot",
        ));
    }
    Ok(())
}

fn validate_candidate_ready(
    candidate: &Path,
    snapshot: &SourceSnapshot,
) -> Result<(), MigrationError> {
    let connection = open_candidate_read_only(candidate)?;
    validate_candidate_structure(&connection, snapshot)?;
    validate_candidate_content(&connection, snapshot)?;
    Ok(())
}

fn copy_batch(
    source: &Connection,
    candidate: &mut Connection,
    table: &TableSpec,
    cursor: Option<&[CursorValue]>,
    batch_rows: usize,
) -> Result<CopyBatch, MigrationError> {
    let quoted_table = quote_identifier(&table.name);
    let mut params_values = Vec::new();
    let source_sql = if !table.without_rowid {
        match cursor {
            None => {
                params_values.push(Value::Integer(batch_rows as i64));
                format!("SELECT rowid, * FROM {quoted_table} ORDER BY rowid LIMIT ?1")
            }
            Some([CursorValue::Integer(rowid_cursor)]) => {
                params_values.push(Value::Integer(*rowid_cursor));
                params_values.push(Value::Integer(batch_rows as i64));
                format!(
                    "SELECT rowid, * FROM {quoted_table} WHERE rowid > ?1 ORDER BY rowid LIMIT ?2"
                )
            }
            Some(_) => {
                return Err(MigrationError::StateInvalid(
                    "rowid copy cursor does not have one integer value",
                ));
            }
        }
    } else {
        let pk_columns = table
            .pk_indices
            .iter()
            .map(|index| quote_identifier(&table.columns[*index]))
            .collect::<Vec<_>>();
        let mut sql = format!("SELECT * FROM {quoted_table}");
        if let Some(cursor) = cursor {
            if cursor.len() != pk_columns.len() {
                return Err(MigrationError::StateInvalid(
                    "table copy cursor does not match primary key width",
                ));
            }
            for value in cursor {
                params_values.push(cursor_value_to_sql(value)?);
            }
            let placeholders = (1..=pk_columns.len())
                .map(|index| format!("?{index}"))
                .collect::<Vec<_>>()
                .join(", ");
            if pk_columns.len() == 1 {
                sql.push_str(&format!(" WHERE {} > {placeholders}", pk_columns[0]));
            } else {
                sql.push_str(&format!(
                    " WHERE ({}) > ({placeholders})",
                    pk_columns.join(", ")
                ));
            }
        }
        let limit_param = params_values.len() + 1;
        sql.push_str(&format!(
            " ORDER BY {} LIMIT ?{limit_param}",
            pk_columns.join(", ")
        ));
        params_values.push(Value::Integer(batch_rows as i64));
        sql
    };
    let insert_columns = if !table.without_rowid {
        format!(
            "rowid, {}",
            table
                .columns
                .iter()
                .map(|column| quote_identifier(column))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        table
            .columns
            .iter()
            .map(|column| quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let placeholder_count = table.columns.len() + usize::from(!table.without_rowid);
    let placeholders = (1..=placeholder_count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let insert_sql =
        format!("INSERT OR REPLACE INTO {quoted_table} ({insert_columns}) VALUES ({placeholders})");
    let transaction = candidate
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| MigrationError::CandidateInvalid("candidate copy transaction failed"))?;
    let mut source_statement = source
        .prepare(&source_sql)
        .map_err(|_| MigrationError::SourceInvalid("source copy query failed"))?;
    let mut source_rows = source_statement
        .query(params_from_iter(params_values.iter()))
        .map_err(|_| MigrationError::SourceInvalid("source copy query failed"))?;
    let mut insert = transaction
        .prepare(&insert_sql)
        .map_err(|_| MigrationError::CandidateInvalid("candidate copy insert failed"))?;
    let mut rows = 0u64;
    let mut last_cursor = None;
    while let Some(row) = source_rows
        .next()
        .map_err(|_| MigrationError::SourceInvalid("source row read failed"))?
    {
        let mut values = Vec::with_capacity(placeholder_count);
        if !table.without_rowid {
            values.push(
                row_value(row, 0).map_err(|_| {
                    MigrationError::SourceInvalid("source rowid cannot be converted")
                })?,
            );
            for index in 0..table.columns.len() {
                values.push(row_value(row, index + 1).map_err(|_| {
                    MigrationError::SourceInvalid("source value cannot be converted")
                })?);
            }
        } else {
            for index in 0..table.columns.len() {
                values.push(row_value(row, index).map_err(|_| {
                    MigrationError::SourceInvalid("source value cannot be converted")
                })?);
            }
        }
        insert
            .execute(params_from_iter(values.iter()))
            .map_err(|_| MigrationError::CandidateInvalid("candidate row insert failed"))?;
        rows = rows
            .checked_add(1)
            .ok_or(MigrationError::SourceInvalid("source row count overflow"))?;
        last_cursor = Some(cursor_from_row(row, table)?);
    }
    drop(insert);
    transaction
        .commit()
        .map_err(|_| MigrationError::CandidateInvalid("candidate copy commit failed"))?;
    if rows == 0 {
        last_cursor = None;
    }
    Ok(CopyBatch { rows, last_cursor })
}

struct CopyBatch {
    rows: u64,
    last_cursor: Option<Vec<CursorValue>>,
}

fn cursor_from_row(
    row: &rusqlite::Row<'_>,
    table: &TableSpec,
) -> Result<Vec<CursorValue>, MigrationError> {
    let mut cursor = Vec::new();
    if !table.without_rowid {
        match row.get_ref(0) {
            Ok(ValueRef::Integer(value)) => cursor.push(CursorValue::Integer(value)),
            _ => {
                return Err(MigrationError::SourceInvalid(
                    "source rowid is not an integer",
                ));
            }
        }
    } else {
        for index in &table.pk_indices {
            cursor.push(cursor_from_ref(row.get_ref(*index).map_err(|_| {
                MigrationError::SourceInvalid("source primary key unavailable")
            })?)?);
        }
    }
    Ok(cursor)
}

fn cursor_from_ref(value: ValueRef<'_>) -> Result<CursorValue, MigrationError> {
    match value {
        ValueRef::Null => Ok(CursorValue::Null),
        ValueRef::Integer(value) => Ok(CursorValue::Integer(value)),
        ValueRef::Real(value) => Ok(CursorValue::RealBits(value.to_bits())),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(|text| CursorValue::Text(text.to_owned()))
            .map_err(|_| MigrationError::SourceInvalid("source text is not UTF-8")),
        ValueRef::Blob(bytes) => Ok(CursorValue::BlobHex(hex_encode(bytes))),
    }
}

fn cursor_value_to_sql(value: &CursorValue) -> Result<Value, MigrationError> {
    match value {
        CursorValue::Null => Ok(Value::Null),
        CursorValue::Integer(value) => Ok(Value::Integer(*value)),
        CursorValue::RealBits(bits) => Ok(Value::Real(f64::from_bits(*bits))),
        CursorValue::Text(text) => Ok(Value::Text(text.clone())),
        CursorValue::BlobHex(hex) => {
            hex_decode(hex)
                .map(Value::Blob)
                .ok_or(MigrationError::StateInvalid(
                    "copy cursor blob hex is invalid",
                ))
        }
    }
}

fn row_value(row: &rusqlite::Row<'_>, index: usize) -> Result<Value, ()> {
    match row.get_ref(index).map_err(|_| ())? {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(value) => Ok(Value::Integer(value)),
        ValueRef::Real(value) => Ok(Value::Real(value)),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(|text| Value::Text(text.to_owned()))
            .map_err(|_| ()),
        ValueRef::Blob(bytes) => Ok(Value::Blob(bytes.to_vec())),
    }
}

fn finalize_candidate(
    candidate: &Path,
    schema: &SchemaCatalog,
    auto_increment: &[(String, i64)],
) -> Result<(), MigrationError> {
    let mut connection = open_candidate_read_write(candidate)?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| MigrationError::CandidateInvalid("candidate finalize transaction failed"))?;
    for object in schema
        .objects
        .iter()
        .filter(|object| object.kind != "table")
    {
        let existing: Option<Option<String>> = transaction
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2",
                params![&object.kind, &object.name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| MigrationError::CandidateInvalid("candidate schema lookup failed"))?;
        match existing {
            Some(Some(sql)) if sql == object.sql => {}
            Some(Some(_)) => {
                return Err(MigrationError::CandidateInvalid(
                    "candidate schema object conflicts with the source",
                ));
            }
            Some(None) => {
                return Err(MigrationError::CandidateInvalid(
                    "candidate schema object is not recognized",
                ));
            }
            None => transaction
                .execute_batch(&object.sql)
                .map_err(|_| MigrationError::CandidateInvalid("candidate schema build failed"))?,
        }
    }
    let sequence_exists: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='sqlite_sequence')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| MigrationError::CandidateInvalid("candidate sequence table unavailable"))?;
    if sequence_exists {
        transaction
            .execute("DELETE FROM sqlite_sequence", [])
            .map_err(|_| MigrationError::CandidateInvalid("candidate sequence reset failed"))?;
        for (name, sequence) in auto_increment {
            transaction
                .execute(
                    "INSERT INTO sqlite_sequence(name, seq) VALUES (?1, ?2)",
                    params![name, sequence],
                )
                .map_err(|_| MigrationError::CandidateInvalid("candidate sequence copy failed"))?;
        }
    } else if !auto_increment.is_empty() {
        return Err(MigrationError::CandidateInvalid(
            "candidate lacks the source sequence table",
        ));
    }
    transaction
        .pragma_update(None, "user_version", V2_SCHEMA_VERSION)
        .map_err(|_| MigrationError::CandidateInvalid("candidate version update failed"))?;
    transaction
        .commit()
        .map_err(|_| MigrationError::CandidateInvalid("candidate finalize commit failed"))?;
    connection
        .close()
        .map_err(|_| MigrationError::CandidateInvalid("candidate close failed"))?;
    sync_file_path(candidate)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Migration engine
// ---------------------------------------------------------------------------

fn run_migration(
    source: &Path,
    candidate: &Path,
    batch_rows: usize,
) -> Result<MigrationResult, MigrationError> {
    let (source_canon, candidate_abs) = validate_paths(source, candidate)?;
    let state_path = migration_state_path(&candidate_abs);
    let state_exists = match fs::symlink_metadata(&state_path) {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(_) => {
            return Err(MigrationError::StateInvalid(
                "migration state path cannot be inspected",
            ));
        }
    };
    if state_exists {
        let connection = open_state_read_only(&state_path)?;
        validate_state_database(&connection)?;
        let state = read_state_from_connection(&connection)?;
        drop(connection);
        let snapshot = capture_source_snapshot(&source_canon)?;
        if snapshot.identity != state.source {
            return Err(MigrationError::SourceChanged);
        }
        if state.phase == MigrationPhase::Ready {
            validate_candidate_ready(&candidate_abs, &snapshot)?;
            return Ok(MigrationResult {
                state,
                resumed: true,
                already_ready: true,
            });
        }
        let mut journal = StateJournal::open_existing(&state_path)?;
        let state = run_engine(&snapshot, &candidate_abs, &mut journal, state, batch_rows)?;
        Ok(MigrationResult {
            state,
            resumed: true,
            already_ready: false,
        })
    } else {
        reject_existing_candidate(&candidate_abs)?;
        let snapshot = capture_source_snapshot(&source_canon)?;
        let progress = initial_progress(&snapshot.schema);
        let mut journal = StateJournal::create(&state_path, snapshot.identity.clone(), progress)?;
        let state = journal.current_state()?;
        let state = run_engine(&snapshot, &candidate_abs, &mut journal, state, batch_rows)?;
        Ok(MigrationResult {
            state,
            resumed: false,
            already_ready: false,
        })
    }
}

fn run_engine(
    snapshot: &SourceSnapshot,
    candidate: &Path,
    journal: &mut StateJournal,
    mut state: MigrationState,
    batch_rows: usize,
) -> Result<MigrationState, MigrationError> {
    if state.phase == MigrationPhase::Failed {
        let target = state.failed_from.ok_or(MigrationError::StateInvalid(
            "failed state lacks failed_from",
        ))?;
        if target == MigrationPhase::Ready {
            validate_candidate_ready(candidate, snapshot)?;
            return journal.append(MigrationPhase::Ready, state.progress, None, None);
        }
        state = journal.append(target, state.progress, None, None)?;
    }
    if state.phase == MigrationPhase::Pending {
        maybe_fault("after_pending", Some(candidate))?;
        state = journal.append(MigrationPhase::Copying, state.progress, None, None)?;
    }
    if state.phase == MigrationPhase::Copying {
        state = run_copy_phase(snapshot, candidate, journal, state, batch_rows)?;
    }
    if state.phase == MigrationPhase::Verifying {
        state = run_verify_phase(snapshot, candidate, journal, state)?;
    }
    if state.phase == MigrationPhase::Ready {
        Ok(state)
    } else {
        Err(MigrationError::StateInvalid(
            "migration did not reach the ready phase",
        ))
    }
}

fn run_copy_phase(
    snapshot: &SourceSnapshot,
    candidate: &Path,
    journal: &mut StateJournal,
    state: MigrationState,
    batch_rows: usize,
) -> Result<MigrationState, MigrationError> {
    let mut progress = state.progress.clone();
    ensure_candidate_for_copy(snapshot, candidate, &progress)?;
    let mut candidate_connection = open_candidate_read_write(candidate)?;
    while progress.tables_copied < progress.tables_total {
        let table_index = progress.tables_copied as usize;
        let table = snapshot
            .schema
            .tables
            .get(table_index)
            .ok_or(MigrationError::StateInvalid(
                "copy table index exceeds schema tables",
            ))?;
        if progress.current_table.as_deref() != Some(table.name.as_str()) {
            return Err(MigrationError::StateInvalid(
                "copy current table does not match schema order",
            ));
        }
        let batch = copy_batch(
            &snapshot.connection,
            &mut candidate_connection,
            table,
            progress.copy_cursor.as_deref(),
            batch_rows,
        )?;
        let rows = batch.rows;
        progress.rows_copied = progress
            .rows_copied
            .checked_add(rows)
            .ok_or(MigrationError::StateInvalid("copy row count overflow"))?;
        if rows == 0 || rows < batch_rows as u64 {
            progress.tables_copied = progress
                .tables_copied
                .checked_add(1)
                .ok_or(MigrationError::StateInvalid("copy table count overflow"))?;
            progress.current_table_rows = 0;
            progress.copy_cursor = None;
            progress.current_table = if progress.tables_copied < progress.tables_total {
                Some(
                    snapshot
                        .schema
                        .tables
                        .get(progress.tables_copied as usize)
                        .ok_or(MigrationError::StateInvalid(
                            "copy next table exceeds schema tables",
                        ))?
                        .name
                        .clone(),
                )
            } else {
                None
            };
        } else {
            progress.current_table_rows = progress.current_table_rows.checked_add(rows).ok_or(
                MigrationError::StateInvalid("copy table row count overflow"),
            )?;
            progress.copy_cursor = batch.last_cursor;
        }
        journal.append(MigrationPhase::Copying, progress.clone(), None, None)?;
        if rows > 0 {
            maybe_fault("during_copying", Some(candidate))?;
        }
        if progress.copy_cursor.is_some() {
            maybe_fault("during_copying_rows", Some(candidate))?;
        }
    }
    drop(candidate_connection);
    finalize_candidate(candidate, &snapshot.schema, &snapshot.auto_increment)?;
    let state = journal.append(MigrationPhase::Verifying, progress, None, None)?;
    maybe_fault("after_copying", Some(candidate))?;
    Ok(state)
}

fn run_verify_phase(
    snapshot: &SourceSnapshot,
    candidate: &Path,
    journal: &mut StateJournal,
    state: MigrationState,
) -> Result<MigrationState, MigrationError> {
    let mut progress = state.progress.clone();
    if progress.tables_copied != progress.tables_total {
        return Err(MigrationError::StateInvalid(
            "verification cannot start before copying completes",
        ));
    }
    {
        let connection = open_candidate_read_only(candidate)?;
        validate_candidate_structure(&connection, snapshot)?;
    }
    while progress.tables_verified < progress.tables_total {
        let index = progress.tables_verified as usize;
        let table = snapshot
            .schema
            .tables
            .get(index)
            .ok_or(MigrationError::StateInvalid(
                "verify table index exceeds schema tables",
            ))?;
        let expected =
            snapshot
                .logical
                .tables
                .get(&table.name)
                .ok_or(MigrationError::SourceInvalid(
                    "source snapshot lacks a table digest",
                ))?;
        let connection = open_candidate_read_only(candidate)?;
        let actual = table_digest(&connection, &table.name)
            .map_err(|_| MigrationError::CandidateInvalid("candidate table digest failed"))?;
        if actual != *expected {
            return Err(MigrationError::CandidateInvalid(
                "candidate table contents do not match the source snapshot",
            ));
        }
        progress.tables_verified = progress
            .tables_verified
            .checked_add(1)
            .ok_or(MigrationError::StateInvalid("verify table count overflow"))?;
        progress.rows_verified = progress
            .rows_verified
            .checked_add(actual.rows)
            .ok_or(MigrationError::StateInvalid("verify row count overflow"))?;
        journal.append(MigrationPhase::Verifying, progress.clone(), None, None)?;
        maybe_fault("during_verifying", Some(candidate))?;
    }
    validate_candidate_ready(candidate, snapshot)?;
    maybe_fault("after_verifying", Some(candidate))?;
    journal.append(MigrationPhase::Ready, progress, None, None)
}

// ---------------------------------------------------------------------------
// Small reusable helpers
// ---------------------------------------------------------------------------

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    options.open(path)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn sync_file_path(path: &Path) -> Result<(), MigrationError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(MigrationError::Io)?;
    file.sync_all().map_err(MigrationError::Io)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn hex_decode(encoded: &str) -> Option<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) || !encoded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        decoded.push(u8::try_from((high << 4) | low).ok()?);
    }
    Some(decoded)
}

#[cfg(test)]
pub mod test_faults {
    use super::MigrationError;
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum FaultPoint {
        AfterPending,
        DuringCopying,
        DuringCopyingRows,
        AfterCopying,
        DuringVerifying,
        AfterVerifying,
    }

    impl FaultPoint {
        fn as_str(self) -> &'static str {
            match self {
                Self::AfterPending => "after_pending",
                Self::DuringCopying => "during_copying",
                Self::DuringCopyingRows => "during_copying_rows",
                Self::AfterCopying => "after_copying",
                Self::DuringVerifying => "during_verifying",
                Self::AfterVerifying => "after_verifying",
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum FaultAction {
        Fail,
        Interrupt,
        CorruptCandidate,
    }

    thread_local! {
        static PLAN: RefCell<Option<(&'static str, FaultAction)>> = const { RefCell::new(None) };
        static INTERRUPTED: Cell<bool> = const { Cell::new(false) };
    }

    pub struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            PLAN.with(|plan| *plan.borrow_mut() = None);
            INTERRUPTED.with(|flag| flag.set(false));
        }
    }

    pub fn install(point: FaultPoint, action: FaultAction) -> FaultGuard {
        PLAN.with(|plan| *plan.borrow_mut() = Some((point.as_str(), action)));
        INTERRUPTED.with(|flag| flag.set(false));
        FaultGuard
    }

    pub(crate) fn maybe_fault(
        point: &'static str,
        candidate: Option<&Path>,
    ) -> Result<(), MigrationError> {
        let action = PLAN.with(|plan| {
            plan.borrow()
                .filter(|(expected, _)| *expected == point)
                .map(|(_, action)| action)
        });
        let Some(action) = action else {
            return Ok(());
        };
        match action {
            FaultAction::Fail => Err(MigrationError::InjectedFailure),
            FaultAction::Interrupt => {
                INTERRUPTED.with(|flag| flag.set(true));
                Err(MigrationError::InjectedFailure)
            }
            FaultAction::CorruptCandidate => {
                if let Some(path) = candidate
                    && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path)
                {
                    let _ = file.set_len(256);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn take_interrupted() -> bool {
        INTERRUPTED.with(|flag| flag.replace(false))
    }
}

#[cfg(test)]
mod tests {
    use super::test_faults::{FaultAction, FaultPoint, install as install_fault};
    use super::*;
    use crate::Store;
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationQuery,
        ObservationStore,
    };
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    const SOURCE: &str = "harness.c01-unit";
    static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let base = Path::new("/tmp/opencode/agenturm-v2-c01-tests");
            fs::create_dir_all(base).expect("create synthetic temporary root");
            let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
            fs::create_dir(&root).expect("create isolated synthetic scratch");
            Self { root }
        }

        fn legacy_dir(&self) -> PathBuf {
            let dir = self.root.join("legacy");
            fs::create_dir(&dir).expect("create isolated legacy directory");
            dir
        }

        fn candidate_dir(&self) -> PathBuf {
            let dir = self.root.join("v2");
            fs::create_dir_all(&dir).expect("create isolated candidate directory");
            dir
        }

        fn source_db(&self) -> PathBuf {
            self.legacy_dir().join("history.sqlite")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn activity(index: usize) -> Observation {
        Observation {
            harness_id: ExtensionId::parse(SOURCE).expect("synthetic source ID"),
            event_id: format!("v2-c01-unit-event-{index:04}"),
            revision: 0,
            identity: ObservationIdentity::session(format!("unit-session-{}", index % 3)),
            observed_at_unix_ns: 1_700_000_000_000_000_000 + index as u64,
            kind: ObservationKind::Activity {
                category: "work".into(),
            },
        }
    }

    fn seed_source(scratch: &Scratch, observations: usize) -> PathBuf {
        let db = scratch.source_db();
        let mut store = Store::open(&db).expect("open legacy schema-35 source");
        let mut cursor: Option<String> = None;
        for (batch_index, chunk) in (0..observations).collect::<Vec<_>>().chunks(64).enumerate() {
            let rows = chunk
                .iter()
                .map(|index| activity(*index))
                .collect::<Vec<_>>();
            let next = format!("unit-cursor-{batch_index}");
            let outcome = store
                .commit(SOURCE, cursor.as_deref(), &next, &rows)
                .expect("seed synthetic legacy observations");
            assert_eq!(outcome.inserted, chunk.len());
            cursor = Some(next);
        }
        drop(store);
        let connection = Connection::open(&db).expect("open seeded store to seal journal");
        let mode: String = connection
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .expect("seal legacy journal mode");
        assert!(mode.eq_ignore_ascii_case("delete"));
        drop(connection);
        let _ = fs::remove_file(suffixed(&db, "-wal"));
        let _ = fs::remove_file(suffixed(&db, "-shm"));
        db
    }

    fn sha256_file(path: &Path) -> String {
        let bytes = fs::read(path).expect("read file for hash");
        let mut hash = Sha256::new();
        hash.update(&bytes);
        format!("{:x}", hash.finalize())
    }

    fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
        let mut entries = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read synthetic fixture directory") {
                let entry = entry.expect("read directory entry");
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).expect("inspect fixture entry");
                let relative = path
                    .strip_prefix(root)
                    .expect("entry under fixture root")
                    .to_string_lossy()
                    .into_owned();
                if metadata.is_dir() {
                    stack.push(path);
                } else if metadata.is_file() {
                    entries.insert(relative, sha256_file(&path));
                } else {
                    entries.insert(relative, "non-file".into());
                }
            }
        }
        entries
    }

    fn table_counts(path: &Path) -> BTreeMap<String, i64> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open for counts");
        let names = connection
            .prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .expect("prepare table list")
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query table list")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect table list");
        let mut counts = BTreeMap::new();
        for name in names {
            let quoted = quote_identifier(&name);
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {quoted}"), [], |row| {
                    row.get(0)
                })
                .expect("count fixture table");
            counts.insert(name, count);
        }
        counts
    }

    fn candidate_counts(candidate: &Path) -> BTreeMap<String, i64> {
        let handle = open_v2_candidate(candidate).expect("candidate opens");
        let mut counts = BTreeMap::new();
        for name in handle.table_names().expect("candidate table names") {
            let count = handle
                .table_row_count(&name)
                .expect("candidate table count");
            counts.insert(name, i64::try_from(count).expect("count fits i64"));
        }
        counts
    }

    fn assert_source_recoverable(
        source: &Path,
        expected: &BTreeMap<String, String>,
        observations: i64,
    ) {
        let root = source.parent().expect("source parent");
        assert_eq!(&tree_hashes(root), expected);
        let reader = Store::open_read_only(source).expect("legacy source stays readable");
        let rows = reader
            .query_observations(&ObservationQuery::latest(10_000))
            .expect("query legacy source");
        assert_eq!(rows.observations.len() as i64, observations);
    }

    fn assert_transitions_match(candidate: &Path, state: &MigrationState) {
        let transitions = read_migration_transitions(candidate, 4096).unwrap();
        assert!(!transitions.is_empty());
        assert_eq!(transitions.last().unwrap().sequence, state.sequence);
        assert_eq!(transitions.last().unwrap().progress, state.progress);
        assert_eq!(transitions.last().unwrap().source, state.source);
    }

    #[test]
    fn v2_c01_resume() {
        let scratch = Scratch::new("resume");
        let source = seed_source(&scratch, 11);
        let source_before = tree_hashes(source.parent().unwrap());
        let candidate = scratch.candidate_dir().join("candidate.sqlite");

        {
            let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
            let interrupted = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
                .expect_err("copy interruption must not complete");
            assert!(matches!(interrupted, MigrationError::InjectedFailure));
        }
        let partial = read_migration_state(&candidate).expect("partial state is valid");
        assert_eq!(partial.phase, MigrationPhase::Copying);
        assert!(partial.progress.rows_copied > 0);
        assert!(partial.progress.current_table.is_some());
        assert!(partial.progress.copy_cursor.is_some());
        assert_transitions_match(&candidate, &partial);
        assert_source_recoverable(&source, &source_before, 11);

        let resumed = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
            .expect("partial migration resumes");
        assert_eq!(resumed.state.phase, MigrationPhase::Ready);
        assert!(resumed.resumed);
        assert!(!resumed.already_ready);
        assert!(resumed.state.sequence > partial.sequence);
        assert_transitions_match(&candidate, &resumed.state);
        assert_eq!(table_counts(&source), candidate_counts(&candidate));
        assert_eq!(candidate_counts(&candidate)["agenturm_observations"], 11);
        assert_source_recoverable(&source, &source_before, 11);
        open_v2_candidate(&candidate).expect("resumed candidate validates");

        let before_state = read_migration_state(&candidate).unwrap();
        assert!(matches!(
            migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 0),
            Err(MigrationError::InvalidInput(_))
        ));
        assert_eq!(read_migration_state(&candidate).unwrap(), before_state);
    }

    #[test]
    fn v2_c01_failure() {
        let scratch = Scratch::new("failure");
        let source = seed_source(&scratch, 9);
        let source_before = tree_hashes(source.parent().unwrap());
        let candidate = scratch.candidate_dir().join("candidate.sqlite");
        {
            let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Fail);
            assert!(matches!(
                migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
                Err(MigrationError::InjectedFailure)
            ));
        }
        let failed = read_migration_state(&candidate).expect("failed state recorded");
        assert_eq!(failed.phase, MigrationPhase::Failed);
        assert_eq!(failed.failed_from, Some(MigrationPhase::Copying));
        assert!(failed.failure_code.is_some());
        assert_source_recoverable(&source, &source_before, 9);
        let resumed = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
            .expect("failed copy resumes");
        assert_eq!(resumed.state.phase, MigrationPhase::Ready);
        assert_eq!(table_counts(&source), candidate_counts(&candidate));
        assert_source_recoverable(&source, &source_before, 9);

        let scratch_changed = Scratch::new("failure-changed");
        let changed_source = seed_source(&scratch_changed, 8);
        let candidate_changed = scratch_changed.candidate_dir().join("changed.sqlite");
        {
            let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
            assert!(matches!(
                migrate_to_v2_candidate_with_batch_rows(&changed_source, &candidate_changed, 2),
                Err(MigrationError::InjectedFailure)
            ));
        }
        let partial = read_migration_state(&candidate_changed).unwrap();
        assert_eq!(partial.phase, MigrationPhase::Copying);
        {
            let mut store = Store::open(&changed_source).expect("synthetic source writable");
            let cursor = store.source_cursor(SOURCE).unwrap();
            let outcome = store
                .commit(
                    SOURCE,
                    cursor.as_deref(),
                    "unit-post-interrupt-cursor",
                    &[activity(100)],
                )
                .expect("mutate source after interruption");
            assert_eq!(outcome.inserted, 1);
        }
        let changed_before = tree_hashes(changed_source.parent().unwrap());
        assert!(matches!(
            migrate_to_v2_candidate_with_batch_rows(&changed_source, &candidate_changed, 2),
            Err(MigrationError::SourceChanged)
        ));
        assert_eq!(
            tree_hashes(changed_source.parent().unwrap()),
            changed_before
        );
        let refused = read_migration_state(&candidate_changed).unwrap();
        assert_eq!(refused.phase, MigrationPhase::Failed);
        assert_eq!(refused.failed_from, Some(MigrationPhase::Copying));
        assert_eq!(refused.failure_code.as_deref(), Some("source_changed"));
        assert_eq!(refused.source, partial.source);
        assert_eq!(
            Store::open_read_only(&changed_source)
                .unwrap()
                .query_observations(&ObservationQuery::latest(100))
                .unwrap()
                .observations
                .len(),
            9
        );

        // A version-only change after partial progress is rejected as an
        // unsupported source schema, records failed state, and remains
        // recoverable when the source version is restored.
        let scratch_version = Scratch::new("failure-version");
        let version_source = seed_source(&scratch_version, 7);
        let version_candidate = scratch_version.candidate_dir().join("version.sqlite");
        {
            let _guard = install_fault(FaultPoint::DuringCopyingRows, FaultAction::Interrupt);
            assert!(matches!(
                migrate_to_v2_candidate_with_batch_rows(&version_source, &version_candidate, 2),
                Err(MigrationError::InjectedFailure)
            ));
        }
        let version_partial = read_migration_state(&version_candidate).unwrap();
        assert_eq!(version_partial.phase, MigrationPhase::Copying);
        {
            let connection = Connection::open(&version_source).unwrap();
            connection.pragma_update(None, "user_version", 34).unwrap();
        }
        assert!(matches!(
            migrate_to_v2_candidate_with_batch_rows(&version_source, &version_candidate, 2),
            Err(MigrationError::UnsupportedSourceSchema(34))
        ));
        let version_refused = read_migration_state(&version_candidate).unwrap();
        assert_eq!(version_refused.phase, MigrationPhase::Failed);
        assert_eq!(version_refused.failed_from, Some(MigrationPhase::Copying));
        assert_eq!(
            version_refused.failure_code.as_deref(),
            Some("unsupported_source_schema")
        );
        assert_eq!(version_refused.source, version_partial.source);
        {
            let connection = Connection::open(&version_source).unwrap();
            connection
                .pragma_update(None, "user_version", V2_SOURCE_SCHEMA_VERSION)
                .unwrap();
        }
        let version_resumed =
            migrate_to_v2_candidate_with_batch_rows(&version_source, &version_candidate, 2)
                .expect("restored source version resumes");
        assert_eq!(version_resumed.state.phase, MigrationPhase::Ready);
        assert_eq!(
            table_counts(&version_source),
            candidate_counts(&version_candidate)
        );

        let scratch_corrupt = Scratch::new("failure-corrupt");
        let corrupt_source = seed_source(&scratch_corrupt, 6);
        let corrupt_before = tree_hashes(corrupt_source.parent().unwrap());
        let corrupt_candidate = scratch_corrupt.candidate_dir().join("corrupt.sqlite");
        {
            let _guard = install_fault(FaultPoint::AfterCopying, FaultAction::CorruptCandidate);
            assert!(matches!(
                migrate_to_v2_candidate(&corrupt_source, &corrupt_candidate),
                Err(MigrationError::CandidateInvalid(_))
            ));
        }
        let corrupt_state = read_migration_state(&corrupt_candidate).unwrap();
        assert_eq!(corrupt_state.phase, MigrationPhase::Failed);
        assert_eq!(corrupt_state.failed_from, Some(MigrationPhase::Verifying));
        assert_eq!(
            corrupt_state.failure_code.as_deref(),
            Some("candidate_invalid")
        );
        assert_source_recoverable(&corrupt_source, &corrupt_before, 6);
        assert!(matches!(
            migrate_to_v2_candidate(&corrupt_source, &corrupt_candidate),
            Err(MigrationError::CandidateInvalid(_))
        ));
        assert_source_recoverable(&corrupt_source, &corrupt_before, 6);
        assert_eq!(
            read_migration_state(&corrupt_candidate).unwrap().phase,
            MigrationPhase::Failed
        );
    }

    #[test]
    fn v2_c01_phases() {
        let cases = [
            (
                FaultPoint::AfterPending,
                FaultAction::Fail,
                MigrationPhase::Pending,
            ),
            (
                FaultPoint::AfterPending,
                FaultAction::Interrupt,
                MigrationPhase::Pending,
            ),
            (
                FaultPoint::DuringCopying,
                FaultAction::Interrupt,
                MigrationPhase::Copying,
            ),
            (
                FaultPoint::DuringCopyingRows,
                FaultAction::Fail,
                MigrationPhase::Copying,
            ),
            (
                FaultPoint::AfterCopying,
                FaultAction::Fail,
                MigrationPhase::Verifying,
            ),
            (
                FaultPoint::DuringVerifying,
                FaultAction::Interrupt,
                MigrationPhase::Verifying,
            ),
            (
                FaultPoint::AfterVerifying,
                FaultAction::Fail,
                MigrationPhase::Verifying,
            ),
            (
                FaultPoint::AfterVerifying,
                FaultAction::Interrupt,
                MigrationPhase::Verifying,
            ),
        ];
        for (index, (point, action, expected_from)) in cases.into_iter().enumerate() {
            let scratch = Scratch::new(&format!("phase-{index}"));
            let source = seed_source(&scratch, 6);
            let source_before = tree_hashes(source.parent().unwrap());
            let candidate = scratch.candidate_dir().join("candidate.sqlite");
            {
                let _guard = install_fault(point, action);
                assert!(
                    matches!(
                        migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2),
                        Err(MigrationError::InjectedFailure)
                    ),
                    "case {index} must inject failure"
                );
            }
            let interrupted =
                read_migration_state(&candidate).expect("state valid after injected failure");
            match action {
                FaultAction::Fail => {
                    assert_eq!(interrupted.phase, MigrationPhase::Failed, "case {index}");
                    assert_eq!(interrupted.failed_from, Some(expected_from), "case {index}");
                    assert!(interrupted.failure_code.is_some(), "case {index}");
                }
                FaultAction::Interrupt => {
                    assert_eq!(interrupted.phase, expected_from, "case {index}");
                    assert!(interrupted.failed_from.is_none(), "case {index}");
                }
                FaultAction::CorruptCandidate => unreachable!(),
            }
            assert_source_recoverable(&source, &source_before, 6);
            let resumed = migrate_to_v2_candidate_with_batch_rows(&source, &candidate, 2)
                .unwrap_or_else(|error| panic!("case {index} did not resume: {error}"));
            assert_eq!(resumed.state.phase, MigrationPhase::Ready, "case {index}");
            assert!(resumed.resumed, "case {index}");
            assert_eq!(
                table_counts(&source),
                candidate_counts(&candidate),
                "case {index}"
            );
            assert_source_recoverable(&source, &source_before, 6);
            assert_transitions_match(&candidate, &resumed.state);
        }
    }

    #[test]
    fn v2_c01_identity_hash() {
        let scratch = Scratch::new("identity-hash");
        let source = seed_source(&scratch, 3);
        let version_changed = scratch.root.join("version-changed.sqlite");
        fs::copy(&source, &version_changed).expect("copy source for version hash control");
        {
            let connection = Connection::open(&version_changed).unwrap();
            connection
                .pragma_update(None, "user_version", V2_SCHEMA_VERSION)
                .unwrap();
        }
        let source_connection =
            Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let changed_connection =
            Connection::open_with_flags(&version_changed, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let source_snapshot = logical_snapshot(&source_connection).unwrap();
        let changed_snapshot = logical_snapshot(&changed_connection).unwrap();
        assert_eq!(source_snapshot.tables, changed_snapshot.tables);
        assert_eq!(
            source_snapshot.schema_shape_sha256,
            changed_snapshot.schema_shape_sha256
        );
        assert_ne!(
            source_snapshot.schema_sha256,
            changed_snapshot.schema_sha256
        );
        assert_ne!(
            source_snapshot.snapshot_sha256,
            changed_snapshot.snapshot_sha256
        );
    }
}
