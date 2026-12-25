//! E07 saved-work and explicit evidence protection.
//!
//! Protection metadata lives in the private workspace sidecar, bound to the
//! compact archive identity (`history_identity`) and to exact source, session,
//! worker, turn, event, revision, history sequence and event digest. Cleanup
//! holds the sidecar Immediate transaction while it rechecks protection and
//! deletes compact evidence, so concurrent explicit pins serialize with
//! maintenance. Missing or unrecognized protection state fails closed.
//!
//! Integration boundary: the orchestrator owns compact maintenance and backup
//! entrypoints. `run_protection_maintenance` operates on validated module-local
//! connections/transactions and does not alter compact schema version, shared
//! capabilities or legacy `Store` retention. Backup/restore copies the sidecar
//! as a whole; explicit pins are bound to `history_identity`, which is stable
//! across compact archive backups, while task rows continue to use the
//! workspace ledger's own rebind flow.
//!
//! Legacy Python continuity proofs carry no proven compact event identity and
//! cannot be mapped to a bounded protection target. Rather than guessing or
//! ignoring a saved-work reference, protection resolution treats a legacy
//! continuity reference as unresolved and fails closed for the whole workspace
//! before deleting any compact evidence; tests assert the fail-closed contract
//! preserves existing evidence.

#![allow(dead_code)]

use crate::evidence_locator::{self, LocatorState, ObservationLocator};
use crate::replay_index::{RetiredEvent, record_retired_events_in};
use crate::workspace_ledger::{
    self, ApprovedTaskSource, TaskSourceProof, WorkspaceAnchor, WorkspaceError, WorkspaceLedger,
};
use agenturm_kernel::ExtensionId;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

const PROTECTION_SCHEMA_VERSION: i64 = 1;
const PROTECTION_META_TABLE: &str = "agenturm_e07_protection_meta";
const PROTECTION_PINS_TABLE: &str = "agenturm_e07_evidence_pins";
const PROTECTION_PINS_INDEX: &str = "agenturm_e07_evidence_pins_by_scope";
pub const MAX_PROTECTION_TASKS: usize = 4096;
pub const MAX_TASK_LINKS_READ: usize = 512;
pub const MAX_TASK_DECISIONS_READ: usize = 128;
pub const MAX_TASK_CONTINUITY_READ: usize = 16;
pub const MAX_PROTECTION_PINS: usize = 4096;
pub const MAX_PROTECTION_REFERENCES: usize = 8192;
pub const MAX_PROTECTION_SCAN_RECORDS: usize = 4096;
pub const MAX_PROTECTION_PAGE_SIZE: usize = 128;
pub const MAX_PROTECTION_MAINTENANCE_BATCH: usize = 256;

const PROTECTION_SCHEMA_SQL: &str = "
CREATE TABLE agenturm_e07_protection_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
    schema_version INTEGER NOT NULL CHECK (schema_version = 1)
);
CREATE TABLE agenturm_e07_evidence_pins (
    pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
    history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    worker_key TEXT NOT NULL,
    turn_key TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
    history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
    event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
    UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
);
CREATE INDEX agenturm_e07_evidence_pins_by_scope
    ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);
";

#[derive(Debug)]
pub enum ProtectionError {
    Workspace(WorkspaceError),
    Sqlite(rusqlite::Error),
    Locator(String),
    Replay(String),
    Identity(String),
    MissingWorkspaceLedger,
    UnrecognizedLedger(&'static str),
    Invalid(&'static str),
    EvidenceUnavailable,
    UnresolvedProtection(&'static str),
    ReferenceLimitExceeded,
}

impl fmt::Display for ProtectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace(error) => error.fmt(formatter),
            Self::Sqlite(error) => error.fmt(formatter),
            Self::Locator(message) => write!(formatter, "evidence locator error: {message}"),
            Self::Replay(message) => write!(formatter, "replay index error: {message}"),
            Self::Identity(message) => write!(formatter, "archive identity error: {message}"),
            Self::MissingWorkspaceLedger => {
                formatter.write_str("workspace protection ledger is missing")
            }
            Self::UnrecognizedLedger(message) => write!(formatter, "{message}"),
            Self::Invalid(message) => formatter.write_str(message),
            Self::EvidenceUnavailable => formatter.write_str("pinned evidence is unavailable"),
            Self::UnresolvedProtection(message) => {
                write!(formatter, "protection state is unresolved: {message}")
            }
            Self::ReferenceLimitExceeded => {
                formatter.write_str("saved-work reference bound exceeded")
            }
        }
    }
}

impl std::error::Error for ProtectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Workspace(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<WorkspaceError> for ProtectionError {
    fn from(error: WorkspaceError) -> Self {
        Self::Workspace(error)
    }
}

impl From<rusqlite::Error> for ProtectionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<evidence_locator::EvidenceLocatorError> for ProtectionError {
    fn from(error: evidence_locator::EvidenceLocatorError) -> Self {
        Self::Locator(error.to_string())
    }
}

impl From<crate::replay_index::ReplayIndexError> for ProtectionError {
    fn from(error: crate::replay_index::ReplayIndexError) -> Self {
        Self::Replay(error.to_string())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProvenEventIdentity {
    pub history_sequence: u64,
    pub event_digest: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PinnedEvidence {
    pub pin_id: u64,
    pub anchor: WorkspaceAnchor,
    pub event_id: String,
    pub revision: u32,
    pub identity: ProvenEventIdentity,
    pub created_at_unix_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceAvailability {
    Hot,
    Archive,
    HotAndArchive,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReferenceOrigin {
    TaskAnchor { task_id: u64 },
    TaskDecision { task_id: u64, decision_id: u64 },
    TaskContinuity { task_id: u64, approval_id: u64 },
    Pin { pin_id: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DanglingReference {
    pub origin: ReferenceOrigin,
    pub anchor: WorkspaceAnchor,
    pub event_id: Option<String>,
    pub revision: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EvidenceReferenceStatus {
    pub origin: ReferenceOrigin,
    pub anchor: WorkspaceAnchor,
    pub event_id: Option<String>,
    pub revision: Option<u32>,
    pub availability: EvidenceAvailability,
    pub dangling: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedTaskEvidenceReport {
    pub task_id: u64,
    pub archived: bool,
    pub revision: u64,
    pub references: Vec<EvidenceReferenceStatus>,
    pub dangling_reference_count: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProtectedByteAccounting {
    pub hot_records: u64,
    pub hot_bytes: u64,
    pub archive_blocks: u64,
    pub archive_records: u64,
    pub archive_stored_bytes: u64,
    pub archive_uncompressed_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MaintenanceReport {
    pub cutoff_unix_ns: u64,
    pub accounting: ProtectedByteAccounting,
    pub removed_hot_records: u64,
    pub removed_archive_blocks: u64,
    pub deferred_protected_hot_records: u64,
    pub deferred_protected_archive_blocks: u64,
    pub deferred_unresolved_hot_records: u64,
    pub deferred_unresolved_archive_blocks: u64,
    pub more_work: bool,
    pub dangling_references: Vec<DanglingReference>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProtectionMeta {
    history_identity: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PinRecord {
    pin_id: u64,
    anchor: WorkspaceAnchor,
    event_id: String,
    revision: u32,
    history_sequence: u64,
    event_digest: [u8; 32],
    created_at_unix_ns: u64,
}

#[derive(Clone, Debug)]
struct ScopeReference {
    origin: ReferenceOrigin,
    anchor: WorkspaceAnchor,
}

#[derive(Clone, Debug)]
struct ExactReference {
    origin: ReferenceOrigin,
    anchor: WorkspaceAnchor,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: Option<u64>,
}

#[derive(Clone, Debug, Default)]
struct ProtectionInputs {
    pins: Vec<PinRecord>,
    scope_references: Vec<ScopeReference>,
    exact_references: Vec<ExactReference>,
}

impl ProtectionInputs {
    fn reference_count(&self) -> usize {
        // Every pin is represented once in exact_references by load_protection_inputs.
        self.scope_references.len() + self.exact_references.len()
    }
}

fn current_unix_ns() -> Result<u64, ProtectionError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .filter(|value| *value > 0 && *value <= i64::MAX as u64)
        .ok_or(ProtectionError::Invalid(
            "cannot timestamp evidence protection write",
        ))
}

fn compact_history_identity(compact: &Connection) -> Result<String, ProtectionError> {
    crate::read_history_identity(compact)
        .map_err(|error| ProtectionError::Identity(error.to_string()))
}

fn require_current_workspace_schema(connection: &Connection) -> Result<(), ProtectionError> {
    let version = workspace_ledger::read_protection_schema_version(connection)?;
    if version != workspace_ledger::protection_schema_version() {
        return Err(ProtectionError::UnrecognizedLedger(
            "workspace ledger schema is not current; evidence protection is unresolved",
        ));
    }
    Ok(())
}

fn protection_table_names(connection: &Connection) -> Result<Vec<String>, ProtectionError> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema
         WHERE type = 'table' AND name LIKE 'agenturm_e07_%'
         ORDER BY name",
    )?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names)
}

fn protection_index_count(connection: &Connection) -> Result<i64, ProtectionError> {
    connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type = 'index' AND name = ?1",
            [PROTECTION_PINS_INDEX],
            |row| row.get(0),
        )
        .map_err(ProtectionError::Sqlite)
}

fn require_protection_tables(connection: &Connection) -> Result<(), ProtectionError> {
    let mut expected = vec![
        PROTECTION_PINS_TABLE.to_owned(),
        PROTECTION_META_TABLE.to_owned(),
    ];
    expected.sort();
    if protection_table_names(connection)? != expected || protection_index_count(connection)? != 1 {
        return Err(ProtectionError::UnrecognizedLedger(
            "workspace protection tables are missing or unrecognized",
        ));
    }
    Ok(())
}

fn normalize_schema_sql(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Validates the exact E07 schema contracts (columns, affinity, NOT NULL,
/// primary keys, CHECK constraints, uniqueness, and scope index) so a weaker
/// sidecar cannot be mistaken for a protection state that is clear.
pub(crate) fn validate_protection_schema(connection: &Connection) -> Result<(), ProtectionError> {
    require_protection_tables(connection)?;
    let expected: std::collections::BTreeSet<String> = PROTECTION_SCHEMA_SQL
        .split(';')
        .map(normalize_schema_sql)
        .filter(|statement| !statement.is_empty())
        .collect();
    let mut statement = connection.prepare(
        "SELECT sql FROM sqlite_schema
         WHERE type IN ('table', 'index') AND name LIKE 'agenturm_e07_%'",
    )?;
    let stored: std::collections::BTreeSet<String> = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|row| row.map(|sql| normalize_schema_sql(&sql)))
        .collect::<rusqlite::Result<_>>()?;
    if stored != expected {
        return Err(ProtectionError::UnrecognizedLedger(
            "workspace protection schema is missing expected constraints",
        ));
    }
    Ok(())
}

fn valid_history_identity(identity: &str) -> bool {
    identity.len() == 32
        && identity
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_protection_meta(
    connection: &Connection,
    expected_identity: &str,
) -> Result<ProtectionMeta, ProtectionError> {
    validate_protection_schema(connection)?;
    let row = connection
        .query_row(
            "SELECT history_identity, schema_version
             FROM agenturm_e07_protection_meta WHERE singleton = 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((history_identity, schema_version)) = row else {
        return Err(ProtectionError::UnrecognizedLedger(
            "evidence protection metadata is missing",
        ));
    };
    if schema_version != PROTECTION_SCHEMA_VERSION
        || !valid_history_identity(&history_identity)
        || history_identity != expected_identity
    {
        return Err(ProtectionError::UnrecognizedLedger(
            "evidence protection metadata does not match this archive",
        ));
    }
    let foreign_pins: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_e07_evidence_pins
         WHERE history_identity IS NOT ?1",
        [&history_identity],
        |row| row.get(0),
    )?;
    if foreign_pins != 0 {
        return Err(ProtectionError::UnrecognizedLedger(
            "evidence protection ledger contains foreign pins",
        ));
    }
    Ok(ProtectionMeta { history_identity })
}

pub(super) fn initialize_history_protection(
    ledger: &WorkspaceLedger,
    history_identity: &str,
) -> Result<(), ProtectionError> {
    ledger.ensure_protection_sidecar()?;
    let mut connection = ledger
        .open_protection_connection(true)?
        .ok_or(ProtectionError::MissingWorkspaceLedger)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_current_workspace_schema(&transaction)?;
    ensure_or_create_protection_meta(&transaction, history_identity)?;
    ledger.verify_protection_history()?;
    transaction.commit()?;
    Ok(())
}

fn ensure_or_create_protection_meta(
    connection: &Connection,
    expected_identity: &str,
) -> Result<ProtectionMeta, ProtectionError> {
    if !valid_history_identity(expected_identity) {
        return Err(ProtectionError::Identity(
            "compact history identity is unavailable".to_owned(),
        ));
    }
    if protection_table_names(connection)?.is_empty() {
        connection.execute_batch(PROTECTION_SCHEMA_SQL)?;
        connection.execute(
            "INSERT INTO agenturm_e07_protection_meta
                 (singleton, history_identity, schema_version)
             VALUES (1, ?1, ?2)",
            params![expected_identity, PROTECTION_SCHEMA_VERSION],
        )?;
    }
    read_protection_meta(connection, expected_identity)
}

fn parse_stored_anchor(
    source_id: &str,
    session_id: &str,
    worker_key: &str,
    turn_key: &str,
) -> Result<WorkspaceAnchor, ProtectionError> {
    let harness_id = ExtensionId::parse(source_id)
        .map_err(|_| ProtectionError::UnrecognizedLedger("stored evidence scope is invalid"))?;
    let anchor = WorkspaceAnchor {
        harness_id,
        session_id: session_id.to_owned(),
        worker_id: (!worker_key.is_empty()).then(|| worker_key.to_owned()),
        turn_id: (!turn_key.is_empty()).then(|| turn_key.to_owned()),
    };
    workspace_ledger::validate_protection_anchor(&anchor)
        .map_err(|_| ProtectionError::UnrecognizedLedger("stored evidence scope is invalid"))?;
    Ok(anchor)
}

fn load_pins(
    connection: &Connection,
    history_identity: &str,
) -> Result<Vec<PinRecord>, ProtectionError> {
    let mut statement = connection.prepare(
        "SELECT pin_id, source_id, session_id, worker_key, turn_key,
                event_id, revision, history_sequence, event_digest, created_at_unix_ns
         FROM agenturm_e07_evidence_pins
         WHERE history_identity = ?1
         ORDER BY pin_id
         LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![history_identity, (MAX_PROTECTION_PINS + 1) as i64],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Vec<u8>>(8)?,
                row.get::<_, i64>(9)?,
            ))
        },
    )?;
    let mut pins = Vec::new();
    for row in rows {
        let (
            pin_id,
            source_id,
            session_id,
            worker_key,
            turn_key,
            event_id,
            revision,
            history_sequence,
            digest,
            created_at_unix_ns,
        ) = row?;
        if pins.len() >= MAX_PROTECTION_PINS {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let pin_id = u64::try_from(pin_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnrecognizedLedger(
                "stored evidence pin ID is invalid",
            ))?;
        let revision = u32::try_from(revision).map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin revision is invalid")
        })?;
        let history_sequence = u64::try_from(history_sequence)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnrecognizedLedger(
                "stored evidence pin sequence is invalid",
            ))?;
        let event_digest: [u8; 32] = digest.as_slice().try_into().map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin digest is invalid")
        })?;
        let created_at_unix_ns = u64::try_from(created_at_unix_ns)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnrecognizedLedger(
                "stored evidence pin timestamp is invalid",
            ))?;
        let anchor = parse_stored_anchor(&source_id, &session_id, &worker_key, &turn_key)?;
        workspace_ledger::validate_protection_request(&anchor, &event_id)
            .map_err(|_| ProtectionError::UnrecognizedLedger("stored evidence pin is invalid"))?;
        pins.push(PinRecord {
            pin_id,
            anchor,
            event_id,
            revision,
            history_sequence,
            event_digest,
            created_at_unix_ns,
        });
    }
    Ok(pins)
}

/// Reads pins from a read-only snapshot of the workspace sidecar. An absent
/// E07 schema cannot prove that no pins exist and therefore fails closed; only
/// a recognized pin schema with a successful empty query establishes clear.
pub(crate) fn read_snapshot_evidence_pins(
    connection: &Connection,
    expected_identity: &str,
) -> Result<Vec<PinnedEvidence>, ProtectionError> {
    if protection_table_names(connection)?.is_empty() {
        return Err(ProtectionError::UnrecognizedLedger(
            "evidence protection schema is missing",
        ));
    }
    read_protection_meta(connection, expected_identity)?;
    let pins = load_pins(connection, expected_identity)?;
    Ok(pins
        .into_iter()
        .map(|pin| PinnedEvidence {
            pin_id: pin.pin_id,
            anchor: pin.anchor,
            event_id: pin.event_id,
            revision: pin.revision,
            identity: ProvenEventIdentity {
                history_sequence: pin.history_sequence,
                event_digest: pin.event_digest,
            },
            created_at_unix_ns: pin.created_at_unix_ns,
        })
        .collect())
}

fn reference_anchor(
    source_id: String,
    session_id: String,
    worker_key: &str,
    turn_key: &str,
) -> Result<WorkspaceAnchor, ProtectionError> {
    parse_stored_anchor(&source_id, &session_id, worker_key, turn_key)
}

fn parse_task_proof(value: &str) -> Result<TaskSourceProof, ProtectionError> {
    let proof: TaskSourceProof = serde_json::from_str(value)
        .map_err(|_| ProtectionError::UnresolvedProtection("saved task proof cannot be decoded"))?;
    workspace_ledger::validate_protection_proof(&proof)
        .map_err(|_| ProtectionError::UnresolvedProtection("saved task proof is invalid"))?;
    Ok(proof)
}

fn exact_from_task_proof(origin: ReferenceOrigin, proof: TaskSourceProof) -> ExactReference {
    ExactReference {
        origin,
        anchor: proof.anchor,
        event_id: proof.event_id,
        revision: proof.revision,
        observed_at_unix_ns: Some(proof.observed_at_unix_ns),
    }
}

fn load_global_task_references(
    connection: &Connection,
    history_binding: &[u8; 32],
) -> Result<(Vec<ScopeReference>, Vec<ExactReference>), ProtectionError> {
    let mut scope_references = Vec::new();
    let mut exact_references = Vec::new();

    let mut link_statement = connection.prepare(
        "SELECT l.task_id, l.source_id, l.session_id, l.worker_key, l.turn_key
         FROM agenturm_task_links l
         JOIN agenturm_saved_tasks t ON t.id = l.task_id
         WHERE t.history_binding = ?1
         ORDER BY l.id
         LIMIT ?2",
    )?;
    let link_rows = link_statement.query_map(
        params![
            history_binding.as_slice(),
            (MAX_PROTECTION_REFERENCES + 1) as i64
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        },
    )?;
    for row in link_rows {
        let (task_id, source_id, session_id, worker_key, turn_key) = row?;
        let task_id = u64::try_from(task_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnresolvedProtection(
                "saved task link has an invalid task ID",
            ))?;
        let anchor = reference_anchor(source_id, session_id, &worker_key, &turn_key)?;
        scope_references.push(ScopeReference {
            origin: ReferenceOrigin::TaskAnchor { task_id },
            anchor,
        });
        check_reference_limit(scope_references.len() + exact_references.len())?;
    }

    let mut decision_statement = connection.prepare(
        "SELECT d.id, d.task_id, d.source_json
         FROM agenturm_task_decisions d
         JOIN agenturm_saved_tasks t ON t.id = d.task_id
         WHERE t.history_binding = ?1 AND d.source_json IS NOT NULL
         ORDER BY d.id
         LIMIT ?2",
    )?;
    let decision_rows = decision_statement.query_map(
        params![
            history_binding.as_slice(),
            (MAX_PROTECTION_REFERENCES + 1) as i64
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    )?;
    for row in decision_rows {
        let (decision_id, task_id, source_json) = row?;
        let decision_id = u64::try_from(decision_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnresolvedProtection(
                "saved task decision has an invalid ID",
            ))?;
        let task_id = u64::try_from(task_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnresolvedProtection(
                "saved task decision has an invalid task ID",
            ))?;
        let proof = parse_task_proof(&source_json)?;
        exact_references.push(exact_from_task_proof(
            ReferenceOrigin::TaskDecision {
                task_id,
                decision_id,
            },
            proof,
        ));
        check_reference_limit(scope_references.len() + exact_references.len())?;
    }

    let mut continuity_statement = connection.prepare(
        "SELECT c.id, c.task_id, c.source_json
         FROM agenturm_task_continuity c
         JOIN agenturm_saved_tasks t ON t.id = c.task_id
         WHERE t.history_binding = ?1
         ORDER BY c.id
         LIMIT ?2",
    )?;
    let continuity_rows = continuity_statement.query_map(
        params![
            history_binding.as_slice(),
            (MAX_PROTECTION_REFERENCES + 1) as i64
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    )?;
    for row in continuity_rows {
        let (approval_id, task_id, source_json) = row?;
        let approval_id = u64::try_from(approval_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnresolvedProtection(
                "saved task continuity has an invalid ID",
            ))?;
        let task_id = u64::try_from(task_id)
            .ok()
            .filter(|value| *value > 0)
            .ok_or(ProtectionError::UnresolvedProtection(
                "saved task continuity has an invalid task ID",
            ))?;
        let source: ApprovedTaskSource = serde_json::from_str(&source_json).map_err(|_| {
            ProtectionError::UnresolvedProtection("saved task continuity source cannot be decoded")
        })?;
        match source {
            ApprovedTaskSource::Native(proof) => {
                workspace_ledger::validate_protection_proof(&proof).map_err(|_| {
                    ProtectionError::UnresolvedProtection("saved task continuity proof is invalid")
                })?;
                exact_references.push(exact_from_task_proof(
                    ReferenceOrigin::TaskContinuity {
                        task_id,
                        approval_id,
                    },
                    proof,
                ));
            }
            ApprovedTaskSource::Python(_) => {
                return Err(ProtectionError::UnresolvedProtection(
                    "legacy task continuity reference has no proven event identity",
                ));
            }
        }
        check_reference_limit(scope_references.len() + exact_references.len())?;
    }

    Ok((scope_references, exact_references))
}

fn check_reference_limit(count: usize) -> Result<(), ProtectionError> {
    if count > MAX_PROTECTION_REFERENCES {
        return Err(ProtectionError::ReferenceLimitExceeded);
    }
    Ok(())
}

fn load_protection_inputs(
    connection: &Connection,
    history_binding: &[u8; 32],
    history_identity: &str,
) -> Result<ProtectionInputs, ProtectionError> {
    let pins = load_pins(connection, history_identity)?;
    let (scope_references, task_exact) = load_global_task_references(connection, history_binding)?;
    let mut exact_references = Vec::with_capacity(pins.len() + task_exact.len());
    for pin in &pins {
        exact_references.push(ExactReference {
            origin: ReferenceOrigin::Pin { pin_id: pin.pin_id },
            anchor: pin.anchor.clone(),
            event_id: pin.event_id.clone(),
            revision: pin.revision,
            observed_at_unix_ns: None,
        });
    }
    exact_references.extend(task_exact);
    let inputs = ProtectionInputs {
        pins,
        scope_references,
        exact_references,
    };
    check_reference_limit(inputs.reference_count())?;
    Ok(inputs)
}

fn source_key_for_id(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<i64>, ProtectionError> {
    crate::v2_identity::lookup_source(connection, source_id)
        .map(|source| source.map(|key| key.sql_value()))
        .map_err(|error| ProtectionError::Identity(error.to_string()))
}

fn source_id_for_key(connection: &Connection, source_key: i64) -> Result<String, ProtectionError> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )
        .optional()?;
    let bytes = bytes.ok_or(ProtectionError::UnresolvedProtection(
        "evidence locator references an unknown source key",
    ))?;
    String::from_utf8(bytes).map_err(|_| {
        ProtectionError::UnresolvedProtection("stored source identity is not valid UTF-8")
    })
}

fn active_hot_observation_exists(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
) -> Result<bool, ProtectionError> {
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_observations
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
               AND history_sequence = ?4 AND event_digest = ?5
         )",
        params![
            locator.source_key,
            locator.event_id,
            i64::from(locator.revision),
            i64::try_from(locator.history_sequence).map_err(|_| {
                ProtectionError::UnresolvedProtection("history sequence exceeds SQLite range")
            })?,
            locator.event_digest.as_slice(),
        ],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn archive_block_exists(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    source_id: &str,
) -> Result<bool, ProtectionError> {
    let LocatorState::Archive { block_id, .. } = locator.state else {
        return Ok(false);
    };
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_evidence_blocks
             WHERE block_id = ?1 AND source_id = ?2
               AND session_id IS ?3
         )",
        params![block_id, source_id, locator.session_id.as_deref()],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn verify_active_locator_target(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    source_id: &str,
) -> Result<(), ProtectionError> {
    match locator.state {
        LocatorState::Hot => {
            if !active_hot_observation_exists(transaction, locator)? {
                return Err(ProtectionError::UnresolvedProtection(
                    "active hot locator has no matching retained observation",
                ));
            }
        }
        LocatorState::Archive { .. } => {
            if !archive_block_exists(transaction, locator, source_id)? {
                return Err(ProtectionError::UnresolvedProtection(
                    "active archive locator has no matching archive block",
                ));
            }
        }
        LocatorState::Retired => {
            return Err(ProtectionError::UnresolvedProtection(
                "retired locator cannot protect active evidence",
            ));
        }
    }
    Ok(())
}

fn locator_target_available(
    transaction: &Transaction<'_>,
    locator: &ObservationLocator,
    source_id: &str,
) -> Result<bool, ProtectionError> {
    match locator.state {
        LocatorState::Hot => active_hot_observation_exists(transaction, locator),
        LocatorState::Archive { .. } => archive_block_exists(transaction, locator, source_id),
        LocatorState::Retired => Ok(false),
    }
}

fn register_locator(
    transaction: &Transaction<'_>,
    index: &mut ProtectionIndex,
    locator: &ObservationLocator,
    source_id: &str,
) -> Result<(), ProtectionError> {
    match locator.state {
        LocatorState::Hot => {
            verify_active_locator_target(transaction, locator, source_id)?;
            index.protected_hot.insert((
                locator.source_key,
                locator.event_id.clone(),
                locator.revision,
            ));
        }
        LocatorState::Archive { block_id, .. } => {
            verify_active_locator_target(transaction, locator, source_id)?;
            index.protected_blocks.insert(block_id);
        }
        LocatorState::Retired => {}
    }
    Ok(())
}

#[derive(Default)]
struct ProtectionIndex {
    protected_hot: BTreeSet<(i64, String, u32)>,
    protected_blocks: BTreeSet<i64>,
    dangling: Vec<DanglingReference>,
}

fn resolve_exact_reference(
    transaction: &Transaction<'_>,
    index: &mut ProtectionIndex,
    reference: &ExactReference,
    pin_identity: Option<&(u64, [u8; 32])>,
    pin_observed_at: Option<u64>,
) -> Result<(), ProtectionError> {
    let source_id = reference.anchor.harness_id.as_str();
    let Some(source_key) = source_key_for_id(transaction, source_id)? else {
        index.dangling.push(DanglingReference {
            origin: reference.origin.clone(),
            anchor: reference.anchor.clone(),
            event_id: Some(reference.event_id.clone()),
            revision: Some(reference.revision),
        });
        return Ok(());
    };
    let locator = evidence_locator::lookup_locator_in(
        transaction,
        source_key,
        Some(reference.anchor.session_id.as_str()),
        &reference.event_id,
        reference.revision,
        None,
        reference.anchor.worker_id.as_deref(),
        reference.anchor.turn_id.as_deref(),
    )
    .map_err(|error| match error {
        evidence_locator::EvidenceLocatorError::ScopeMismatch => {
            ProtectionError::UnresolvedProtection(
                "saved reference scope does not match its evidence locator",
            )
        }
        other => ProtectionError::from(other),
    })?;
    let Some(locator) = locator else {
        index.dangling.push(DanglingReference {
            origin: reference.origin.clone(),
            anchor: reference.anchor.clone(),
            event_id: Some(reference.event_id.clone()),
            revision: Some(reference.revision),
        });
        return Ok(());
    };
    if locator.state == LocatorState::Retired {
        index.dangling.push(DanglingReference {
            origin: reference.origin.clone(),
            anchor: reference.anchor.clone(),
            event_id: Some(reference.event_id.clone()),
            revision: Some(reference.revision),
        });
        return Ok(());
    }
    if let Some((history_sequence, digest)) = pin_identity
        && (locator.history_sequence != *history_sequence || locator.event_digest != *digest)
    {
        return Err(ProtectionError::UnresolvedProtection(
            "explicit pin identity no longer matches the current evidence locator",
        ));
    }
    if let Some(observed_at) = pin_observed_at
        && locator.observed_at_unix_ns != observed_at
    {
        return Err(ProtectionError::UnresolvedProtection(
            "saved exact reference timestamp does not match its evidence locator",
        ));
    }
    register_locator(transaction, index, &locator, source_id)
}

fn stored_scope_locator(
    session_id: &str,
    row: (i64, String, i64, i64, Vec<u8>, String, Option<i64>),
) -> Result<ObservationLocator, ProtectionError> {
    let (source_key, event_id, revision, history_sequence, digest, state, block_id) = row;
    let revision = u32::try_from(revision).map_err(|_| {
        ProtectionError::UnresolvedProtection("evidence locator revision is invalid")
    })?;
    let history_sequence = u64::try_from(history_sequence)
        .ok()
        .filter(|value| *value > 0)
        .ok_or(ProtectionError::UnresolvedProtection(
            "evidence locator sequence is invalid",
        ))?;
    let event_digest: [u8; 32] = digest
        .as_slice()
        .try_into()
        .map_err(|_| ProtectionError::UnresolvedProtection("evidence locator digest is invalid"))?;
    Ok(ObservationLocator {
        source_key,
        session_id: Some(session_id.to_owned()),
        event_id,
        revision,
        history_sequence,
        event_digest,
        operation_id: None,
        observed_at_unix_ns: 0,
        worker_id: None,
        turn_id: None,
        state: match state.as_str() {
            "hot" => {
                if block_id.is_some() {
                    return Err(ProtectionError::UnresolvedProtection(
                        "hot locator unexpectedly names an archive block",
                    ));
                }
                LocatorState::Hot
            }
            "archive" => {
                let block_id = block_id.ok_or(ProtectionError::UnresolvedProtection(
                    "archive locator is missing its archive block",
                ))?;
                LocatorState::Archive {
                    block_id,
                    record_ordinal: 0,
                    record_digest: [0; 32],
                }
            }
            _ => {
                return Err(ProtectionError::UnresolvedProtection(
                    "active evidence locator has an unexpected state",
                ));
            }
        },
    })
}

fn resolve_scope_reference(
    transaction: &Transaction<'_>,
    index: &mut ProtectionIndex,
    reference: &ScopeReference,
) -> Result<(), ProtectionError> {
    let anchor = &reference.anchor;
    let Some(source_key) = source_key_for_id(transaction, anchor.harness_id.as_str())? else {
        index.dangling.push(DanglingReference {
            origin: reference.origin.clone(),
            anchor: anchor.clone(),
            event_id: None,
            revision: None,
        });
        return Ok(());
    };
    let mut statement = transaction.prepare(
        "SELECT source_key, event_id, revision, history_sequence, event_digest,
                state, block_id
         FROM agenturm_v4_observation_locators
         WHERE source_key = ?1 AND session_id = ?2
           AND (?3 IS NULL OR (turn_id = ?3 AND worker_id IS ?4))
           AND state IN ('hot', 'archive')
         ORDER BY event_id COLLATE BINARY, revision
         LIMIT ?5",
    )?;
    let limit = MAX_PROTECTION_SCAN_RECORDS + 1;
    let rows = statement.query_map(
        params![
            source_key,
            anchor.session_id,
            anchor.turn_id,
            anchor.worker_id,
            limit as i64,
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Vec<u8>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<i64>>(6)?,
            ))
        },
    )?;
    let mut rows_read = 0usize;
    let mut found_active = false;
    for row in rows {
        rows_read += 1;
        if rows_read > MAX_PROTECTION_SCAN_RECORDS {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let locator = stored_scope_locator(&anchor.session_id, row?)?;
        register_locator(transaction, index, &locator, anchor.harness_id.as_str())?;
        found_active = true;
    }
    if !found_active {
        index.dangling.push(DanglingReference {
            origin: reference.origin.clone(),
            anchor: anchor.clone(),
            event_id: None,
            revision: None,
        });
    }
    Ok(())
}

fn resolve_protection_inputs(
    transaction: &Transaction<'_>,
    inputs: &ProtectionInputs,
) -> Result<ProtectionIndex, ProtectionError> {
    let mut index = ProtectionIndex::default();
    for reference in &inputs.exact_references {
        let pin_identity = match &reference.origin {
            ReferenceOrigin::Pin { pin_id } => inputs
                .pins
                .iter()
                .find(|pin| pin.pin_id == *pin_id)
                .map(|pin| (pin.history_sequence, pin.event_digest)),
            _ => None,
        };
        resolve_exact_reference(
            transaction,
            &mut index,
            reference,
            pin_identity.as_ref(),
            reference.observed_at_unix_ns,
        )?;
    }
    for reference in &inputs.scope_references {
        resolve_scope_reference(transaction, &mut index, reference)?;
    }
    Ok(index)
}

fn protected_accounting(
    transaction: &Transaction<'_>,
    index: &ProtectionIndex,
) -> Result<ProtectedByteAccounting, ProtectionError> {
    let mut accounting = ProtectedByteAccounting::default();
    for (source_key, event_id, revision) in &index.protected_hot {
        let row = transaction
            .query_row(
                "SELECT COALESCE(length(CAST(o.kind_json AS BLOB)), 0),
                        COALESCE((
                            SELECT length(CAST(p.payload_json AS BLOB))
                            FROM agenturm_telemetry_payloads p
                            WHERE p.source_key = o.source_key
                              AND p.event_id = o.event_id
                              AND p.revision = 0
                        ), 0)
                 FROM agenturm_observations o
                 WHERE o.source_key = ?1 AND o.event_id = ?2 COLLATE BINARY
                   AND o.revision = ?3",
                params![source_key, event_id, i64::from(*revision)],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        let Some((kind_bytes, payload_bytes)) = row else {
            return Err(ProtectionError::UnresolvedProtection(
                "protected hot evidence is missing from retained observations",
            ));
        };
        let bytes = u64::try_from(kind_bytes)
            .ok()
            .and_then(|kind| {
                u64::try_from(payload_bytes)
                    .ok()
                    .and_then(|payload| kind.checked_add(payload))
            })
            .ok_or(ProtectionError::UnresolvedProtection(
                "protected hot byte accounting overflowed",
            ))?;
        accounting.hot_records = accounting.hot_records.saturating_add(1);
        accounting.hot_bytes = accounting.hot_bytes.saturating_add(bytes);
    }
    for block_id in &index.protected_blocks {
        let row = transaction
            .query_row(
                "SELECT record_count, uncompressed_len, length(frame)
                 FROM agenturm_evidence_blocks WHERE block_id = ?1",
                [block_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((record_count, uncompressed, stored)) = row else {
            return Err(ProtectionError::UnresolvedProtection(
                "protected archive block is missing",
            ));
        };
        let record_count = u64::try_from(record_count).map_err(|_| {
            ProtectionError::UnresolvedProtection("archive block record count is invalid")
        })?;
        let uncompressed = u64::try_from(uncompressed)
            .map_err(|_| ProtectionError::UnresolvedProtection("archive block size is invalid"))?;
        let stored = u64::try_from(stored).map_err(|_| {
            ProtectionError::UnresolvedProtection("archive block stored size is invalid")
        })?;
        accounting.archive_blocks = accounting.archive_blocks.saturating_add(1);
        accounting.archive_records = accounting.archive_records.saturating_add(record_count);
        accounting.archive_uncompressed_bytes = accounting
            .archive_uncompressed_bytes
            .saturating_add(uncompressed);
        accounting.archive_stored_bytes = accounting.archive_stored_bytes.saturating_add(stored);
    }
    Ok(accounting)
}

fn project_retired_observation(
    transaction: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
    digest: [u8; 32],
) -> Result<(), ProtectionError> {
    let revision_sql = i64::from(revision);
    let current: Option<(i64, Vec<u8>)> = transaction
        .query_row(
            "SELECT revision, event_digest
               FROM agenturm_retired_observations
              WHERE source_id = ?1 AND event_id = ?2
              ORDER BY revision DESC
              LIMIT 1",
            params![source_id, event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((current_revision, current_digest)) = current {
        if revision_sql < current_revision {
            return Ok(());
        }
        if revision_sql == current_revision {
            if current_digest.as_slice() != digest {
                return Err(ProtectionError::Replay(
                    "retired revision projection disagrees with replay index".to_owned(),
                ));
            }
            return Ok(());
        }
        transaction.execute(
            "DELETE FROM agenturm_retired_observations
              WHERE source_id = ?1 AND event_id = ?2 AND revision < ?3",
            params![source_id, event_id, revision_sql],
        )?;
    }
    transaction.execute(
        "INSERT INTO agenturm_retired_observations
             (source_id, event_id, revision, event_digest)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source_id, event_id, revision) DO NOTHING",
        params![source_id, event_id, revision_sql, digest.as_slice()],
    )?;
    Ok(())
}

pub fn pin_evidence(
    ledger: &WorkspaceLedger,
    compact: &Connection,
    anchor: &WorkspaceAnchor,
    event_id: &str,
    revision: u32,
) -> Result<PinnedEvidence, ProtectionError> {
    workspace_ledger::validate_protection_anchor(anchor)?;
    workspace_ledger::validate_protection_request(anchor, event_id)?;
    ledger.ensure_protection_sidecar()?;
    let history_identity = compact_history_identity(compact)?;
    let mut sidecar = ledger
        .open_protection_connection(true)?
        .ok_or(ProtectionError::MissingWorkspaceLedger)?;
    let transaction = sidecar.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_current_workspace_schema(&transaction)?;
    ensure_or_create_protection_meta(&transaction, &history_identity)?;

    let compact_transaction = compact.unchecked_transaction()?;
    let source_key = source_key_for_id(&compact_transaction, anchor.harness_id.as_str())?
        .ok_or(ProtectionError::EvidenceUnavailable)?;
    let locator = match evidence_locator::lookup_locator_in(
        &compact_transaction,
        source_key,
        Some(anchor.session_id.as_str()),
        event_id,
        revision,
        None,
        anchor.worker_id.as_deref(),
        anchor.turn_id.as_deref(),
    ) {
        Ok(Some(locator)) if locator.state != LocatorState::Retired => locator,
        Ok(_) | Err(evidence_locator::EvidenceLocatorError::ScopeMismatch) => {
            return Err(ProtectionError::EvidenceUnavailable);
        }
        Err(error) => return Err(error.into()),
    };
    verify_active_locator_target(&compact_transaction, &locator, anchor.harness_id.as_str())?;
    let history_sequence = i64::try_from(locator.history_sequence)
        .map_err(|_| ProtectionError::Invalid("history sequence exceeds SQLite range"))?;
    let created_at_unix_ns = current_unix_ns()?;
    let inserted = transaction.execute(
        "INSERT INTO agenturm_e07_evidence_pins
             (history_identity, source_id, session_id, worker_key, turn_key,
              event_id, revision, history_sequence, event_digest, created_at_unix_ns)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(history_identity, source_id, session_id, worker_key, turn_key,
                     event_id, revision)
         DO NOTHING",
        params![
            history_identity,
            anchor.harness_id.as_str(),
            anchor.session_id,
            anchor.worker_id.as_deref().unwrap_or(""),
            anchor.turn_id.as_deref().unwrap_or(""),
            event_id,
            i64::from(revision),
            history_sequence,
            locator.event_digest.as_slice(),
            created_at_unix_ns,
        ],
    )?;
    let pin = if inserted == 0 {
        let existing = transaction.query_row(
            "SELECT pin_id, history_sequence, event_digest, created_at_unix_ns
             FROM agenturm_e07_evidence_pins
             WHERE history_identity = ?1 AND source_id = ?2 AND session_id = ?3
               AND worker_key = ?4 AND turn_key = ?5 AND event_id = ?6
               AND revision = ?7",
            params![
                history_identity,
                anchor.harness_id.as_str(),
                anchor.session_id,
                anchor.worker_id.as_deref().unwrap_or(""),
                anchor.turn_id.as_deref().unwrap_or(""),
                event_id,
                i64::from(revision),
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )?;
        let pin_id = u64::try_from(existing.0).map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin ID is invalid")
        })?;
        let existing_sequence = u64::try_from(existing.1).map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin sequence is invalid")
        })?;
        let existing_digest: [u8; 32] = existing.2.as_slice().try_into().map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin digest is invalid")
        })?;
        if existing_sequence != locator.history_sequence || existing_digest != locator.event_digest
        {
            return Err(ProtectionError::UnresolvedProtection(
                "existing evidence pin identity conflicts with the current locator",
            ));
        }
        let created_at = u64::try_from(existing.3).map_err(|_| {
            ProtectionError::UnrecognizedLedger("stored evidence pin timestamp is invalid")
        })?;
        PinnedEvidence {
            pin_id,
            anchor: anchor.clone(),
            event_id: event_id.to_owned(),
            revision,
            identity: ProvenEventIdentity {
                history_sequence: existing_sequence,
                event_digest: existing_digest,
            },
            created_at_unix_ns: created_at,
        }
    } else {
        let pin_id = u64::try_from(transaction.last_insert_rowid()).map_err(|_| {
            ProtectionError::UnrecognizedLedger("inserted evidence pin ID is invalid")
        })?;
        PinnedEvidence {
            pin_id,
            anchor: anchor.clone(),
            event_id: event_id.to_owned(),
            revision,
            identity: ProvenEventIdentity {
                history_sequence: locator.history_sequence,
                event_digest: locator.event_digest,
            },
            created_at_unix_ns,
        }
    };
    drop(compact_transaction);
    #[cfg(test)]
    race_hook::arrive(anchor.harness_id.as_str(), &anchor.session_id, event_id);
    ledger.verify_protection_history()?;
    transaction.commit()?;
    Ok(pin)
}

pub fn unpin_evidence(
    ledger: &WorkspaceLedger,
    compact: &Connection,
    anchor: &WorkspaceAnchor,
    event_id: &str,
    revision: u32,
) -> Result<bool, ProtectionError> {
    workspace_ledger::validate_protection_anchor(anchor)?;
    workspace_ledger::validate_protection_request(anchor, event_id)?;
    let history_identity = compact_history_identity(compact)?;
    let mut sidecar = ledger
        .open_protection_connection(true)?
        .ok_or(ProtectionError::MissingWorkspaceLedger)?;
    let transaction = sidecar.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_current_workspace_schema(&transaction)?;
    read_protection_meta(&transaction, &history_identity)?;
    let removed = transaction.execute(
        "DELETE FROM agenturm_e07_evidence_pins
         WHERE history_identity = ?1 AND source_id = ?2 AND session_id = ?3
           AND worker_key = ?4 AND turn_key = ?5 AND event_id = ?6 AND revision = ?7",
        params![
            history_identity,
            anchor.harness_id.as_str(),
            anchor.session_id,
            anchor.worker_id.as_deref().unwrap_or(""),
            anchor.turn_id.as_deref().unwrap_or(""),
            event_id,
            i64::from(revision),
        ],
    )?;
    ledger.verify_protection_history()?;
    transaction.commit()?;
    Ok(removed > 0)
}

pub fn list_evidence_pins(
    ledger: &WorkspaceLedger,
    compact: &Connection,
) -> Result<Vec<PinnedEvidence>, ProtectionError> {
    let history_identity = compact_history_identity(compact)?;
    let mut sidecar = ledger
        .open_protection_connection(false)?
        .ok_or(ProtectionError::MissingWorkspaceLedger)?;
    let transaction = sidecar.transaction()?;
    require_current_workspace_schema(&transaction)?;
    read_protection_meta(&transaction, &history_identity)?;
    let pins = load_pins(&transaction, &history_identity)?;
    Ok(pins
        .into_iter()
        .map(|pin| PinnedEvidence {
            pin_id: pin.pin_id,
            anchor: pin.anchor,
            event_id: pin.event_id,
            revision: pin.revision,
            identity: ProvenEventIdentity {
                history_sequence: pin.history_sequence,
                event_digest: pin.event_digest,
            },
            created_at_unix_ns: pin.created_at_unix_ns,
        })
        .collect())
}

fn inactive_availability() -> EvidenceAvailability {
    EvidenceAvailability::Unavailable
}

fn scope_availability(
    transaction: &Transaction<'_>,
    anchor: &WorkspaceAnchor,
) -> Result<EvidenceAvailability, ProtectionError> {
    let Some(source_key) = source_key_for_id(transaction, anchor.harness_id.as_str())? else {
        return Ok(inactive_availability());
    };
    let mut statement = transaction.prepare(
        "SELECT source_key, event_id, revision, history_sequence, event_digest,
                state, block_id
         FROM agenturm_v4_observation_locators
         WHERE source_key = ?1 AND session_id = ?2
           AND (?3 IS NULL OR (turn_id = ?3 AND worker_id IS ?4))
           AND state IN ('hot', 'archive')
         LIMIT ?5",
    )?;
    let limit = MAX_PROTECTION_SCAN_RECORDS + 1;
    let rows = statement.query_map(
        params![
            source_key,
            anchor.session_id,
            anchor.turn_id,
            anchor.worker_id,
            limit as i64,
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Vec<u8>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<i64>>(6)?,
            ))
        },
    )?;
    let mut hot = false;
    let mut archive = false;
    let mut count = 0usize;
    for row in rows {
        count += 1;
        if count > MAX_PROTECTION_SCAN_RECORDS {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let locator = stored_scope_locator(&anchor.session_id, row?)?;
        if !locator_target_available(transaction, &locator, anchor.harness_id.as_str())? {
            continue;
        }
        match locator.state {
            LocatorState::Hot => hot = true,
            LocatorState::Archive { .. } => archive = true,
            LocatorState::Retired => {}
        }
    }
    Ok(match (hot, archive) {
        (true, true) => EvidenceAvailability::HotAndArchive,
        (true, false) => EvidenceAvailability::Hot,
        (false, true) => EvidenceAvailability::Archive,
        (false, false) => EvidenceAvailability::Unavailable,
    })
}

fn exact_availability(
    transaction: &Transaction<'_>,
    reference: &ExactReference,
) -> Result<EvidenceAvailability, ProtectionError> {
    let Some(source_key) = source_key_for_id(transaction, reference.anchor.harness_id.as_str())?
    else {
        return Ok(EvidenceAvailability::Unavailable);
    };
    let locator = match evidence_locator::lookup_locator_in(
        transaction,
        source_key,
        Some(reference.anchor.session_id.as_str()),
        &reference.event_id,
        reference.revision,
        None,
        reference.anchor.worker_id.as_deref(),
        reference.anchor.turn_id.as_deref(),
    ) {
        Ok(locator) => locator,
        Err(evidence_locator::EvidenceLocatorError::ScopeMismatch) => {
            return Err(ProtectionError::UnresolvedProtection(
                "saved reference scope does not match its evidence locator",
            ));
        }
        Err(evidence_locator::EvidenceLocatorError::CorruptState(_)) => {
            return Ok(EvidenceAvailability::Unavailable);
        }
        Err(error) => return Err(error.into()),
    };
    let Some(locator) = locator else {
        return Ok(EvidenceAvailability::Unavailable);
    };
    if locator.state == LocatorState::Retired {
        return Ok(EvidenceAvailability::Unavailable);
    }
    if let Some(observed_at) = reference.observed_at_unix_ns
        && locator.observed_at_unix_ns != observed_at
    {
        return Err(ProtectionError::UnresolvedProtection(
            "saved exact reference timestamp does not match its evidence locator",
        ));
    }
    if !locator_target_available(transaction, &locator, reference.anchor.harness_id.as_str())? {
        return Ok(EvidenceAvailability::Unavailable);
    }
    Ok(match locator.state {
        LocatorState::Hot => EvidenceAvailability::Hot,
        LocatorState::Archive { .. } => EvidenceAvailability::Archive,
        LocatorState::Retired => EvidenceAvailability::Unavailable,
    })
}

fn load_task_references_for_report(
    connection: &Connection,
    history_binding: &[u8; 32],
    task_id: u64,
) -> Result<(Vec<ScopeReference>, Vec<ExactReference>), ProtectionError> {
    let mut scope_references = Vec::new();
    let mut exact_references = Vec::new();
    let task_id_sql = i64::try_from(task_id)
        .map_err(|_| ProtectionError::Invalid("task ID exceeds SQLite range"))?;

    let mut link_statement = connection.prepare(
        "SELECT l.source_id, l.session_id, l.worker_key, l.turn_key
         FROM agenturm_task_links l
         JOIN agenturm_saved_tasks t ON t.id = l.task_id
         WHERE l.task_id = ?1 AND t.history_binding = ?2
         ORDER BY l.id
         LIMIT ?3",
    )?;
    let link_rows = link_statement.query_map(
        params![
            task_id_sql,
            history_binding.as_slice(),
            (MAX_TASK_LINKS_READ + 1) as i64
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )?;
    for row in link_rows {
        if scope_references.len() >= MAX_TASK_LINKS_READ {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let (source_id, session_id, worker_key, turn_key) = row?;
        let anchor = reference_anchor(source_id, session_id, &worker_key, &turn_key)?;
        scope_references.push(ScopeReference {
            origin: ReferenceOrigin::TaskAnchor { task_id },
            anchor,
        });
    }

    let mut decision_statement = connection.prepare(
        "SELECT d.id, d.source_json
         FROM agenturm_task_decisions d
         JOIN agenturm_saved_tasks t ON t.id = d.task_id
         WHERE d.task_id = ?1 AND t.history_binding = ?2 AND d.source_json IS NOT NULL
         ORDER BY d.id
         LIMIT ?3",
    )?;
    let decision_rows = decision_statement.query_map(
        params![
            task_id_sql,
            history_binding.as_slice(),
            (MAX_TASK_DECISIONS_READ + 1) as i64
        ],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    )?;
    for row in decision_rows {
        if exact_references.len() >= MAX_TASK_DECISIONS_READ {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let (decision_id, source_json) = row?;
        let decision_id = u64::try_from(decision_id).map_err(|_| {
            ProtectionError::UnresolvedProtection("saved task decision has an invalid ID")
        })?;
        let proof = parse_task_proof(&source_json)?;
        exact_references.push(exact_from_task_proof(
            ReferenceOrigin::TaskDecision {
                task_id,
                decision_id,
            },
            proof,
        ));
    }

    let mut continuity_statement = connection.prepare(
        "SELECT c.id, c.source_json
         FROM agenturm_task_continuity c
         JOIN agenturm_saved_tasks t ON t.id = c.task_id
         WHERE c.task_id = ?1 AND t.history_binding = ?2
         ORDER BY c.id
         LIMIT ?3",
    )?;
    let continuity_rows = continuity_statement.query_map(
        params![
            task_id_sql,
            history_binding.as_slice(),
            (MAX_TASK_CONTINUITY_READ + 1) as i64
        ],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    )?;
    let mut continuity_count = 0usize;
    for row in continuity_rows {
        continuity_count += 1;
        if continuity_count > MAX_TASK_CONTINUITY_READ {
            return Err(ProtectionError::ReferenceLimitExceeded);
        }
        let (approval_id, source_json) = row?;
        let approval_id = u64::try_from(approval_id).map_err(|_| {
            ProtectionError::UnresolvedProtection("saved task continuity has an invalid ID")
        })?;
        let source: ApprovedTaskSource = serde_json::from_str(&source_json).map_err(|_| {
            ProtectionError::UnresolvedProtection("saved task continuity source cannot be decoded")
        })?;
        match source {
            ApprovedTaskSource::Native(proof) => {
                workspace_ledger::validate_protection_proof(&proof).map_err(|_| {
                    ProtectionError::UnresolvedProtection("saved task continuity proof is invalid")
                })?;
                exact_references.push(exact_from_task_proof(
                    ReferenceOrigin::TaskContinuity {
                        task_id,
                        approval_id,
                    },
                    proof,
                ));
            }
            ApprovedTaskSource::Python(_) => {
                return Err(ProtectionError::UnresolvedProtection(
                    "legacy task continuity reference has no proven event identity",
                ));
            }
        }
    }
    Ok((scope_references, exact_references))
}

pub fn inspect_saved_task_evidence(
    ledger: &WorkspaceLedger,
    compact: &Connection,
    task_id: u64,
) -> Result<Option<SavedTaskEvidenceReport>, ProtectionError> {
    let Some(sidecar) = ledger.open_protection_connection(false)? else {
        return Ok(None);
    };
    let transaction = sidecar.unchecked_transaction()?;
    let compact_transaction = compact.unchecked_transaction()?;
    require_current_workspace_schema(&transaction)?;
    let history_binding = ledger.protection_binding();
    let task_row = transaction
        .query_row(
            "SELECT archived, revision FROM agenturm_saved_tasks
             WHERE id = ?1 AND history_binding = ?2",
            params![
                i64::try_from(task_id)
                    .map_err(|_| ProtectionError::Invalid("task ID exceeds SQLite range"))?,
                history_binding.as_slice(),
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((archived, revision)) = task_row else {
        return Ok(None);
    };
    if !protection_table_names(&transaction)?.is_empty() {
        let identity = compact_history_identity(compact)?;
        read_protection_meta(&transaction, &identity)?;
    }
    let (scope_references, exact_references) =
        load_task_references_for_report(&transaction, &history_binding, task_id)?;
    let mut references = Vec::with_capacity(scope_references.len() + exact_references.len());
    let mut dangling_count = 0u64;
    for reference in &exact_references {
        let availability = exact_availability(&compact_transaction, reference)?;
        let dangling = availability == EvidenceAvailability::Unavailable;
        if dangling {
            dangling_count += 1;
        }
        references.push(EvidenceReferenceStatus {
            origin: reference.origin.clone(),
            anchor: reference.anchor.clone(),
            event_id: Some(reference.event_id.clone()),
            revision: Some(reference.revision),
            availability,
            dangling,
        });
    }
    for reference in &scope_references {
        let availability = scope_availability(&compact_transaction, &reference.anchor)?;
        let dangling = availability == EvidenceAvailability::Unavailable;
        if dangling {
            dangling_count += 1;
        }
        references.push(EvidenceReferenceStatus {
            origin: reference.origin.clone(),
            anchor: reference.anchor.clone(),
            event_id: None,
            revision: None,
            availability,
            dangling,
        });
    }
    Ok(Some(SavedTaskEvidenceReport {
        task_id,
        archived: archived != 0,
        revision: u64::try_from(revision)
            .map_err(|_| ProtectionError::UnrecognizedLedger("saved task revision is invalid"))?,
        references,
        dangling_reference_count: dangling_count,
    }))
}

fn validate_locator_schema_probe(transaction: &Transaction<'_>) -> Result<(), ProtectionError> {
    let probe = evidence_locator::lookup_locator_in(
        transaction,
        1,
        None,
        "e07-locator-schema-probe",
        0,
        None,
        None,
        None,
    );
    match probe {
        Ok(_) => Ok(()),
        Err(error) => Err(ProtectionError::from(error)),
    }
}

fn retire_hot_candidate(
    transaction: &Transaction<'_>,
    source_key: i64,
    event_id: &str,
    revision: u32,
    history_sequence: u64,
    event_digest: [u8; 32],
) -> Result<(), ProtectionError> {
    let source_id = source_id_for_key(transaction, source_key)?;
    record_retired_events_in(
        transaction,
        &[RetiredEvent {
            source_id: source_id.clone(),
            event_id: event_id.to_owned(),
            revision,
            event_digest,
        }],
    )?;
    project_retired_observation(transaction, &source_id, event_id, revision, event_digest)?;
    let changed = evidence_locator::set_locator_state_in(
        transaction,
        source_key,
        event_id,
        revision,
        history_sequence,
        event_digest,
        LocatorState::Retired,
    )?;
    if !changed {
        return Err(ProtectionError::UnresolvedProtection(
            "hot locator was already retired inside maintenance",
        ));
    }
    let deleted = transaction.execute(
        "DELETE FROM agenturm_observations
         WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3",
        params![source_key, event_id, i64::from(revision)],
    )?;
    if deleted != 1 {
        return Err(ProtectionError::UnresolvedProtection(
            "hot observation changed inside maintenance",
        ));
    }
    let remaining: i64 = transaction.query_row(
        "SELECT COUNT(*) FROM agenturm_observations
         WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY",
        params![source_key, event_id],
        |row| row.get(0),
    )?;
    if remaining == 0 {
        transaction.execute(
            "DELETE FROM agenturm_telemetry_payloads
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = 0",
            params![source_key, event_id],
        )?;
    }
    Ok(())
}

fn retire_archive_block(
    transaction: &Transaction<'_>,
    block_id: i64,
) -> Result<bool, ProtectionError> {
    let locators = match evidence_locator::archived_locators_for_block_in(transaction, block_id) {
        Ok(locators) => locators,
        Err(error) => {
            return Err(ProtectionError::from(error));
        }
    };
    if locators.is_empty() {
        return Ok(false);
    }
    let mut retired = Vec::with_capacity(locators.len());
    let mut source_ids: BTreeMap<i64, String> = BTreeMap::new();
    for locator in &locators {
        let LocatorState::Archive {
            block_id: expected_block,
            record_ordinal,
            record_digest,
        } = locator.state
        else {
            return Ok(false);
        };
        if expected_block != block_id {
            return Ok(false);
        }
        let source_id = match source_ids.get(&locator.source_key) {
            Some(source_id) => source_id.clone(),
            None => {
                let source_id = source_id_for_key(transaction, locator.source_key)?;
                source_ids.insert(locator.source_key, source_id.clone());
                source_id
            }
        };
        retired.push((
            locator.source_key,
            source_id,
            locator.event_id.clone(),
            locator.revision,
            locator.history_sequence,
            locator.event_digest,
            record_ordinal,
            record_digest,
        ));
    }
    let replay_events = retired
        .iter()
        .map(|item| RetiredEvent {
            source_id: item.1.clone(),
            event_id: item.2.clone(),
            revision: item.3,
            event_digest: item.5,
        })
        .collect::<Vec<_>>();
    record_retired_events_in(transaction, &replay_events)?;
    for item in &retired {
        project_retired_observation(transaction, &item.1, &item.2, item.3, item.5)?;
        let changed = transaction.execute(
            "UPDATE agenturm_v4_observation_locators
             SET state = 'retired', block_id = NULL, record_ordinal = NULL, record_digest = NULL
             WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
               AND history_sequence = ?4 AND event_digest = ?5
               AND state = 'archive' AND block_id = ?6
               AND record_ordinal = ?7 AND record_digest = ?8",
            params![
                item.0,
                item.2,
                i64::from(item.3),
                i64::try_from(item.4).map_err(|_| {
                    ProtectionError::UnresolvedProtection(
                        "archive locator sequence exceeds SQLite range",
                    )
                })?,
                item.5.as_slice(),
                block_id,
                item.6,
                item.7.as_slice(),
            ],
        )?;
        if changed != 1 {
            return Err(ProtectionError::UnresolvedProtection(
                "archive locator changed inside maintenance",
            ));
        }
    }
    let deleted = transaction.execute(
        "DELETE FROM agenturm_evidence_blocks WHERE block_id = ?1",
        [block_id],
    )?;
    if deleted != 1 {
        return Err(ProtectionError::UnresolvedProtection(
            "archive block changed inside maintenance",
        ));
    }
    Ok(true)
}

pub fn run_protection_maintenance(
    ledger: &WorkspaceLedger,
    compact: &mut Connection,
    cutoff_unix_ns: u64,
) -> Result<MaintenanceReport, ProtectionError> {
    let history_identity = compact_history_identity(compact)?;
    let mut sidecar = ledger
        .open_protection_connection(true)?
        .ok_or(ProtectionError::MissingWorkspaceLedger)?;
    let sidecar_transaction = sidecar.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_current_workspace_schema(&sidecar_transaction)?;
    read_protection_meta(&sidecar_transaction, &history_identity)?;
    let inputs = load_protection_inputs(
        &sidecar_transaction,
        &ledger.protection_binding(),
        &history_identity,
    )?;

    let compact_transaction = compact.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_locator_schema_probe(&compact_transaction)?;
    let index = resolve_protection_inputs(&compact_transaction, &inputs)?;
    let accounting = protected_accounting(&compact_transaction, &index)?;

    let cutoff_sql = i64::try_from(cutoff_unix_ns)
        .map_err(|_| ProtectionError::Invalid("retention cutoff exceeds SQLite range"))?;
    let mut removed_hot_records = 0u64;
    let mut removed_archive_blocks = 0u64;
    let mut deferred_protected_hot_records = 0u64;
    let mut deferred_protected_archive_blocks = 0u64;
    let mut deferred_unresolved_hot_records = 0u64;
    let mut deferred_unresolved_archive_blocks = 0u64;
    let mut more_work = false;

    let mut cursor: (i64, String, i64) = (0, String::new(), -1);
    let mut scanned_hot = 0usize;
    while scanned_hot < MAX_PROTECTION_SCAN_RECORDS {
        let batch_limit =
            (MAX_PROTECTION_SCAN_RECORDS - scanned_hot).min(MAX_PROTECTION_MAINTENANCE_BATCH);
        let mut statement = compact_transaction.prepare(
            "SELECT source_key, event_id, revision, history_sequence, event_digest
             FROM agenturm_observations
             WHERE observed_at_unix_ns < ?1
               AND (source_key > ?2
                    OR (source_key = ?2
                        AND (event_id > ?3
                             OR (event_id = ?3 AND revision > ?4))))
             ORDER BY source_key, event_id COLLATE BINARY, revision
             LIMIT ?5",
        )?;
        let rows = statement.query_map(
            params![cutoff_sql, cursor.0, cursor.1, cursor.2, batch_limit as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            },
        )?;
        let mut batch_count = 0usize;
        for row in rows {
            let (source_key, event_id, revision_sql, history_sequence_sql, digest) = row?;
            batch_count += 1;
            scanned_hot += 1;
            cursor = (source_key, event_id.clone(), revision_sql);
            let revision = u32::try_from(revision_sql).map_err(|_| {
                ProtectionError::UnresolvedProtection("retained observation revision is invalid")
            })?;
            if index
                .protected_hot
                .contains(&(source_key, event_id.clone(), revision))
            {
                deferred_protected_hot_records += 1;
                continue;
            }
            let history_sequence = u64::try_from(history_sequence_sql)
                .ok()
                .filter(|value| *value > 0);
            let event_digest: Option<[u8; 32]> = digest.as_slice().try_into().ok();
            let (Some(history_sequence), Some(event_digest)) = (history_sequence, event_digest)
            else {
                deferred_unresolved_hot_records += 1;
                continue;
            };
            let locator_row = compact_transaction
                .query_row(
                    "SELECT history_sequence, event_digest, state, block_id
                     FROM agenturm_v4_observation_locators
                     WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY
                       AND revision = ?3",
                    params![source_key, event_id, revision_sql],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Vec<u8>>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(ProtectionError::Sqlite)?;
            let Some((locator_sequence, locator_digest, state, block_id)) = locator_row else {
                deferred_unresolved_hot_records += 1;
                continue;
            };
            let locator_sequence = u64::try_from(locator_sequence).ok();
            let locator_digest: Option<[u8; 32]> = locator_digest.as_slice().try_into().ok();
            if state != "hot"
                || block_id.is_some()
                || locator_sequence != Some(history_sequence)
                || locator_digest != Some(event_digest)
            {
                deferred_unresolved_hot_records += 1;
                continue;
            }
            retire_hot_candidate(
                &compact_transaction,
                source_key,
                &event_id,
                revision,
                history_sequence,
                event_digest,
            )?;
            removed_hot_records += 1;
        }
        if batch_count < batch_limit {
            break;
        }
    }
    if scanned_hot >= MAX_PROTECTION_SCAN_RECORDS {
        let has_more: bool = compact_transaction.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_observations
                 WHERE observed_at_unix_ns < ?1
                   AND (source_key > ?2
                        OR (source_key = ?2
                            AND (event_id > ?3
                                 OR (event_id = ?3 AND revision > ?4))))
             )",
            params![cutoff_sql, cursor.0, cursor.1, cursor.2],
            |row| row.get(0),
        )?;
        more_work |= has_more;
    }

    let mut block_cursor = 0i64;
    let mut scanned_archive = 0usize;
    while scanned_archive < MAX_PROTECTION_SCAN_RECORDS {
        let batch_limit =
            (MAX_PROTECTION_SCAN_RECORDS - scanned_archive).min(MAX_PROTECTION_MAINTENANCE_BATCH);
        let mut statement = compact_transaction.prepare(
            "SELECT block_id, last_observed_at_unix_ns
             FROM agenturm_evidence_blocks
             WHERE last_observed_at_unix_ns < ?1 AND block_id > ?2
             ORDER BY block_id
             LIMIT ?3",
        )?;
        let rows = statement.query_map(
            params![cutoff_sql, block_cursor, batch_limit as i64],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let mut batch_count = 0usize;
        for row in rows {
            let (block_id, _last_observed) = row?;
            batch_count += 1;
            scanned_archive += 1;
            block_cursor = block_id;
            if index.protected_blocks.contains(&block_id) {
                deferred_protected_archive_blocks += 1;
                continue;
            }
            match retire_archive_block(&compact_transaction, block_id)? {
                true => removed_archive_blocks += 1,
                false => deferred_unresolved_archive_blocks += 1,
            }
        }
        if batch_count < batch_limit {
            break;
        }
    }
    if scanned_archive >= MAX_PROTECTION_SCAN_RECORDS {
        let has_more: bool = compact_transaction.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_evidence_blocks
                 WHERE last_observed_at_unix_ns < ?1 AND block_id > ?2
             )",
            params![cutoff_sql, block_cursor],
            |row| row.get(0),
        )?;
        more_work |= has_more;
    }

    ledger.verify_protection_history()?;
    compact_transaction.commit()?;
    sidecar_transaction.commit()?;
    Ok(MaintenanceReport {
        cutoff_unix_ns,
        accounting,
        removed_hot_records,
        removed_archive_blocks,
        deferred_protected_hot_records,
        deferred_protected_archive_blocks,
        deferred_unresolved_hot_records,
        deferred_unresolved_archive_blocks,
        more_work,
        dangling_references: index.dangling,
    })
}

#[cfg(test)]
mod race_hook {
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct State {
        key: Option<(String, String, String)>,
        entered: bool,
        released: bool,
    }

    static STATE: OnceLock<(Mutex<State>, Condvar)> = OnceLock::new();

    fn state() -> &'static (Mutex<State>, Condvar) {
        STATE.get_or_init(|| (Mutex::new(State::default()), Condvar::new()))
    }

    pub fn arm(source_id: &str, session_id: &str, event_id: &str) {
        let (lock, _) = state();
        let mut state = lock.lock().expect("race hook lock");
        state.key = Some((
            source_id.to_owned(),
            session_id.to_owned(),
            event_id.to_owned(),
        ));
        state.entered = false;
        state.released = false;
    }

    pub fn arrive(source_id: &str, session_id: &str, event_id: &str) {
        let (lock, condvar) = state();
        let mut state = lock.lock().expect("race hook lock");
        let matches = state
            .key
            .as_ref()
            .is_some_and(|key| key.0 == source_id && key.1 == session_id && key.2 == event_id);
        if !matches || state.released {
            return;
        }
        state.entered = true;
        condvar.notify_all();
        while !state.released {
            state = condvar.wait(state).expect("race hook wait");
        }
    }

    pub fn wait_until_entered(timeout: Duration) -> bool {
        let (lock, condvar) = state();
        let deadline = Instant::now() + timeout;
        let mut state = lock.lock().expect("race hook lock");
        while !state.entered {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, timed_out) = condvar
                .wait_timeout(state, remaining)
                .expect("race hook timed wait");
            state = next;
            if timed_out.timed_out() && !state.entered {
                return false;
            }
        }
        true
    }

    pub fn release() {
        let (lock, condvar) = state();
        let mut state = lock.lock().expect("race hook lock");
        state.released = true;
        condvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_blocks::EvidenceOwner;
    use crate::workspace_ledger::{
        ApprovedTaskSource, LegacyTaskOccurrence, LegacyTaskScope, LegacyTaskSourceProof,
        SavedTaskDecision, TaskDecisionInput, TaskDecisionKind, TaskDraftApproval,
        WorkspaceHistory,
    };
    use crate::{
        ObservationBatch, ObservationIdentity, ObservationKind, StoredObservation, StoredScope,
    };
    use agenturm_kernel::ExtensionId;
    use rusqlite::{Connection, OpenFlags, params};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    const SOURCE: &str = "fixture.e07";
    const SESSION: &str = "e07-session";
    const TURN: &str = "e07-turn";
    const DOMAIN: &str = "e07-domain";
    const HIDDEN_TITLE: &str = "SECRET_TITLE_e07_private";
    const HIDDEN_NOTE: &str = "SECRET_NOTE_e07_private";
    const HIDDEN_DECISION: &str = "SECRET_DECISION_e07_private";
    const HIDDEN_ARCHIVE: &[u8] = b"SECRET_ARCHIVE_PAYLOAD_e07_private";

    static NEXT_ROOT: AtomicU64 = AtomicU64::new(1);

    struct Fixture {
        root: PathBuf,
        compact_path: PathBuf,
        connection: Connection,
        ledger: WorkspaceLedger,
        cursor: Option<String>,
        sequence: u64,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Clone)]
    struct CompactVerifier {
        path: PathBuf,
    }

    impl WorkspaceHistory for CompactVerifier {
        fn contains_anchor(&self, anchor: &WorkspaceAnchor) -> Result<bool, String> {
            let connection =
                Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|error| error.to_string())?;
            connection
                .busy_timeout(Duration::from_secs(5))
                .map_err(|error| error.to_string())?;
            let Some(source_key) =
                crate::v2_identity::lookup_source(&connection, anchor.harness_id.as_str())
                    .map_err(|error| error.to_string())?
            else {
                return Ok(false);
            };
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM agenturm_v4_observation_locators
                     WHERE source_key = ?1 AND session_id = ?2
                       AND (?3 IS NULL OR (turn_id = ?3 AND worker_id IS ?4))
                       AND state IN ('hot', 'archive'))",
                    params![
                        source_key.sql_value(),
                        anchor.session_id,
                        anchor.turn_id,
                        anchor.worker_id,
                    ],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())
        }

        fn contains_event(
            &self,
            anchor: &WorkspaceAnchor,
            event_id: &str,
            revision: u32,
        ) -> Result<bool, String> {
            let connection =
                Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|error| error.to_string())?;
            let Some(source_key) =
                crate::v2_identity::lookup_source(&connection, anchor.harness_id.as_str())
                    .map_err(|error| error.to_string())?
            else {
                return Ok(false);
            };
            let transaction = connection
                .unchecked_transaction()
                .map_err(|error| error.to_string())?;
            let locator = evidence_locator::lookup_locator_in(
                &transaction,
                source_key.sql_value(),
                Some(anchor.session_id.as_str()),
                event_id,
                revision,
                None,
                anchor.worker_id.as_deref(),
                anchor.turn_id.as_deref(),
            )
            .map_err(|error| error.to_string())?;
            Ok(locator.is_some_and(|locator| locator.state != LocatorState::Retired))
        }
    }

    fn fixture() -> Fixture {
        let root = PathBuf::from("/tmp/opencode").join(format!(
            "e07-test-{}-{}",
            process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create isolated E07 root");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .expect("private E07 root");
        }
        let compact_path = root.join("history.compact");
        let connection = initialize_compact(&compact_path);
        let ledger = WorkspaceLedger::open_with_history(
            &compact_path,
            CompactVerifier {
                path: compact_path.clone(),
            },
        )
        .expect("open E07 workspace ledger");
        Fixture {
            root,
            compact_path,
            connection,
            ledger,
            cursor: None,
            sequence: 0,
        }
    }

    fn initialize_compact(path: &Path) -> Connection {
        let connection = Connection::open(path).expect("open compact fixture");
        connection
            .busy_timeout(Duration::from_secs(5))
            .expect("set fixture busy timeout");
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .expect("enable fixture foreign keys");
        connection
            .execute_batch("PRAGMA journal_mode = WAL;")
            .expect("enable fixture WAL");
        crate::v2_admission::create_schema(&connection).expect("C05 schema");
        crate::v2_indexes::install_indexes(&connection).expect("C06 indexes");
        crate::v2_projections::install_projection_schema(&connection).expect("C09 projections");
        for fragment in [
            crate::evidence_blocks::SCHEMA_FRAGMENT,
            crate::replay_index::SCHEMA_FRAGMENT,
            crate::work_summary::SCHEMA_FRAGMENT,
            crate::usage_rollup::USAGE_ROLLUP_SCHEMA_FRAGMENT,
            crate::host_rollup::HOST_ROLLUP_SCHEMA_FRAGMENT,
        ] {
            connection.execute_batch(fragment).expect("v3 fragment");
        }
        connection
            .execute_batch(crate::evidence_locator::SCHEMA_FRAGMENT)
            .expect("v4 locator fragment");
        crate::content_grant::create_fresh_v5_schema(&connection).expect("fresh v5 grant schema");
        crate::v5_locator_index::install_fresh_schema(&connection).expect("fresh v5 locator index");
        crate::initialize_history_identity(&connection).expect("history identity");
        connection
    }

    fn open_compact_secondary(path: &Path) -> Connection {
        let connection = Connection::open(path).expect("open secondary compact fixture");
        connection
            .busy_timeout(Duration::from_secs(5))
            .expect("secondary busy timeout");
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .expect("secondary foreign keys");
        connection
    }

    fn anchor(session_id: &str, turn_id: Option<&str>) -> WorkspaceAnchor {
        WorkspaceAnchor {
            harness_id: ExtensionId::parse(SOURCE).expect("fixture source id"),
            session_id: session_id.to_owned(),
            worker_id: None,
            turn_id: turn_id.map(str::to_owned),
        }
    }

    fn event_anchor() -> WorkspaceAnchor {
        anchor(SESSION, Some(TURN))
    }

    fn sidecar_path(compact_path: &Path) -> PathBuf {
        let mut value = compact_path.as_os_str().to_os_string();
        value.push(".workspace.sqlite");
        PathBuf::from(value)
    }

    fn archive_path(compact_path: &Path) -> PathBuf {
        sidecar_path(compact_path)
    }

    fn sidecar_count(compact_path: &Path) -> i64 {
        let path = sidecar_path(compact_path);
        if !path.exists() {
            return 0;
        }
        let connection = Connection::open(&path).expect("open sidecar inspect");
        connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'agenturm_e07_evidence_pins'",
                [],
                |row| row.get(0),
            )
            .expect("count sidecar protection table")
    }

    impl Fixture {
        fn admit_event(&mut self, event_id: &str, observed_at_unix_ns: u64) {
            let next_cursor = format!("e07-cursor-{}", self.sequence);
            self.sequence += 1;
            let event = StoredObservation {
                event_id: event_id.to_owned(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some(SESSION.to_owned()),
                    worker_id: None,
                    turn_id: Some(TURN.to_owned()),
                    operation_id: None,
                },
                observed_at_unix_ns,
                kind: ObservationKind::Activity {
                    category: "work".to_owned(),
                },
            };
            let batch = ObservationBatch::new_deterministic(
                SOURCE,
                self.cursor.clone(),
                next_cursor.clone(),
                vec![event],
            )
            .expect("deterministic batch");
            crate::v2_admission::admit_compact_batch_for_format(
                &mut self.connection,
                &batch,
                true,
                true,
                true,
                false,
            )
            .expect("admit fixture event");
            self.cursor = Some(next_cursor);
        }

        fn archive_event(&mut self, event_id: &str, observed_at_unix_ns: u64) -> i64 {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("begin archive fixture transaction");
            let source_key = crate::v2_identity::lookup_source(&transaction, SOURCE)
                .expect("lookup fixture source")
                .expect("fixture source exists")
                .sql_value();
            let locator = evidence_locator::lookup_locator_in(
                &transaction,
                source_key,
                Some(SESSION),
                event_id,
                0,
                None,
                None,
                Some(TURN),
            )
            .expect("lookup fixture locator")
            .expect("fixture locator exists");
            assert_eq!(locator.state, LocatorState::Hot);
            let owner = EvidenceOwner::new(SOURCE, Some(SESSION.to_owned()), DOMAIN)
                .expect("fixture owner");
            let archived = crate::evidence_blocks::archive_evidence_records_with_assignments_in(
                &transaction,
                &[crate::EvidenceRecord::new(
                    owner,
                    observed_at_unix_ns,
                    HIDDEN_ARCHIVE.to_vec(),
                )],
                100,
            )
            .expect("archive synthetic record");
            let assignment = archived
                .assignments
                .first()
                .expect("archive assignment exists");
            assert!(
                evidence_locator::set_locator_archive_in(
                    &transaction,
                    locator.source_key,
                    &locator.event_id,
                    locator.revision,
                    locator.history_sequence,
                    locator.event_digest,
                    assignment.block_id,
                    u8::try_from(assignment.slot).expect("slot fits u8"),
                    HIDDEN_ARCHIVE,
                )
                .expect("set archive locator")
            );
            assert_eq!(
                transaction
                    .execute(
                        "DELETE FROM agenturm_observations
                         WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                        params![source_key, event_id, 0],
                    )
                    .expect("delete hot fixture observation"),
                1
            );
            transaction.commit().expect("commit archive fixture");
            assignment.block_id
        }

        fn observation_count(&self, event_id: &str) -> i64 {
            self.connection
                .query_row(
                    "SELECT COUNT(*) FROM agenturm_observations WHERE event_id = ?1",
                    [event_id],
                    |row| row.get(0),
                )
                .expect("count fixture observations")
        }

        fn block_exists(&self, block_id: i64) -> bool {
            self.connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM agenturm_evidence_blocks WHERE block_id = ?1)",
                    [block_id],
                    |row| row.get::<_, bool>(0),
                )
                .expect("check archive block")
        }

        fn locator_state(&self, event_id: &str, revision: u32) -> LocatorState {
            let source_key = crate::v2_identity::lookup_source(&self.connection, SOURCE)
                .expect("lookup fixture source")
                .expect("fixture source exists")
                .sql_value();
            let transaction = self
                .connection
                .unchecked_transaction()
                .expect("begin locator read transaction");
            evidence_locator::lookup_locator_in(
                &transaction,
                source_key,
                Some(SESSION),
                event_id,
                revision,
                None,
                None,
                Some(TURN),
            )
            .expect("lookup fixture locator")
            .expect("fixture locator exists")
            .state
        }

        fn sidecar_connection(&self) -> Connection {
            Connection::open(sidecar_path(&self.compact_path)).expect("open fixture sidecar")
        }
    }

    fn fixture_proof(
        source: &str,
        session: &str,
        turn: &str,
        event_id: &str,
        observed_at: u64,
    ) -> TaskSourceProof {
        TaskSourceProof {
            anchor: WorkspaceAnchor {
                harness_id: ExtensionId::parse(source).expect("proof source"),
                session_id: session.to_owned(),
                worker_id: None,
                turn_id: Some(turn.to_owned()),
            },
            event_id: event_id.to_owned(),
            revision: 0,
            observed_at_unix_ns: observed_at,
            grant_sha256: "0".repeat(64),
            excerpt_sha256: "1".repeat(64),
        }
    }

    fn add_decision_with_proof(
        ledger: &WorkspaceLedger,
        task_id: u64,
        revision: u64,
        proof: Option<&TaskSourceProof>,
    ) -> SavedTaskDecision {
        let decision = TaskDecisionInput {
            kind: TaskDecisionKind::Accepted,
            text: HIDDEN_DECISION.to_owned(),
            rationale: "private rationale".to_owned(),
            scope: "private scope".to_owned(),
            supersedes_id: None,
        };
        ledger
            .add_task_decision_with_source(task_id, &decision, Some(revision), proof)
            .expect("add task decision")
            .expect("task exists")
            .1
    }

    fn initialize_protection_sidecar(fixture: &Fixture, anchor: &WorkspaceAnchor, event_id: &str) {
        pin_evidence(&fixture.ledger, &fixture.connection, anchor, event_id, 0)
            .expect("initialize protection metadata");
        assert!(
            unpin_evidence(&fixture.ledger, &fixture.connection, anchor, event_id, 0)
                .expect("remove bootstrap pin")
        );
    }

    #[test]
    fn v2_e07_pin_protected_evidence_survives_expiration_across_both_tiers() {
        let mut fixture = fixture();
        fixture.admit_event("hot-pin-event", 42);
        fixture.admit_event("archive-pin-event", 43);
        let archive_block = fixture.archive_event("archive-pin-event", 43);
        let anchor = event_anchor();

        let hot = pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "hot-pin-event",
            0,
        )
        .expect("pin hot event");
        let archived = pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "archive-pin-event",
            0,
        )
        .expect("pin archive event");
        assert_ne!(hot.identity.event_digest, archived.identity.event_digest);
        assert!(hot.identity.history_sequence > 0);

        let grant_count: i64 = fixture
            .connection
            .query_row("SELECT COUNT(*) FROM agenturm_content_grants", [], |row| {
                row.get(0)
            })
            .expect("count grants");
        assert_eq!(grant_count, 0, "a pin must never create a content grant");

        let pins = list_evidence_pins(&fixture.ledger, &fixture.connection).expect("list pins");
        assert_eq!(pins.len(), 2);

        let report = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("run protected maintenance");
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(report.removed_archive_blocks, 0);
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(report.deferred_protected_archive_blocks, 1);
        assert_eq!(report.accounting.hot_records, 1);
        assert_eq!(report.accounting.archive_blocks, 1);
        assert_eq!(report.accounting.archive_records, 1);
        assert!(report.accounting.hot_bytes > 0);
        assert!(report.accounting.archive_stored_bytes > 0);
        assert!(report.accounting.archive_uncompressed_bytes > 0);
        assert!(report.dangling_references.is_empty());
        assert_eq!(fixture.observation_count("hot-pin-event"), 1);
        assert!(fixture.block_exists(archive_block));
        assert_eq!(fixture.locator_state("hot-pin-event", 0), LocatorState::Hot);
        assert!(matches!(
            fixture.locator_state("archive-pin-event", 0),
            LocatorState::Archive { block_id, .. } if block_id == archive_block
        ));
    }

    #[test]
    fn v2_e07_missing_source_keeps_task_readable_and_labels_unavailable_evidence() {
        let mut fixture = fixture();
        fixture.admit_event("missing-source-protection-anchor", 42);
        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &event_anchor(),
            "missing-source-protection-anchor",
            0,
        )
        .expect("pin unrelated evidence to initialize protection metadata");
        let task = fixture
            .ledger
            .create_task(None, HIDDEN_TITLE, HIDDEN_NOTE)
            .expect("create task");
        let proof = fixture_proof(
            "fixture.e07.missing",
            "missing-session",
            "missing-turn",
            "missing-event",
            42,
        );
        add_decision_with_proof(&fixture.ledger, task.id, task.revision, Some(&proof));

        let handoff = fixture
            .ledger
            .task_handoff(task.id)
            .expect("read task handoff")
            .expect("task remains readable");
        assert_eq!(handoff.task.title, HIDDEN_TITLE);
        assert_eq!(handoff.decisions.len(), 1);

        let report = inspect_saved_task_evidence(&fixture.ledger, &fixture.connection, task.id)
            .expect("inspect task evidence")
            .expect("task exists");
        assert_eq!(report.references.len(), 1);
        assert_eq!(report.dangling_reference_count, 1);
        assert_eq!(
            report.references[0].availability,
            EvidenceAvailability::Unavailable
        );
        assert!(report.references[0].dangling);
        assert_eq!(
            report.references[0].event_id.as_deref(),
            Some("missing-event")
        );

        let serialized = serde_json::to_string(&report).expect("serialize task report");
        assert!(!serialized.contains(HIDDEN_TITLE));
        assert!(!serialized.contains(HIDDEN_NOTE));
        assert!(!serialized.contains(HIDDEN_DECISION));
        assert!(!serialized.contains("private rationale"));

        let maintenance =
            run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
                .expect("run maintenance with dangling reference");
        assert_eq!(maintenance.dangling_references.len(), 1);
        let serialized_maintenance =
            serde_json::to_string(&maintenance).expect("serialize maintenance report");
        assert!(!serialized_maintenance.contains(HIDDEN_TITLE));
        assert!(!serialized_maintenance.contains(HIDDEN_DECISION));
    }

    #[test]
    fn v2_e07_pin_reference_boundary_allows_max_pins_with_task_reference() {
        let mut fixture = fixture();
        fixture.admit_event("boundary-pin-0000", 42);
        let anchor = event_anchor();
        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "boundary-pin-0000",
            0,
        )
        .expect("pin first boundary reference");
        let mut sidecar = fixture.sidecar_connection();
        let history_identity: String = sidecar
            .query_row(
                "SELECT history_identity FROM agenturm_e07_protection_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("read protection history identity");
        {
            let transaction = sidecar.transaction().expect("begin boundary pin insert");
            let mut insert = transaction
                .prepare(
                    "INSERT INTO agenturm_e07_evidence_pins
                     (history_identity, source_id, session_id, worker_key, turn_key,
                      event_id, revision, history_sequence, event_digest, created_at_unix_ns)
                     VALUES (?1, ?2, ?3, '', ?4, ?5, 0, 1, ?6, 1)",
                )
                .expect("prepare boundary pin insert");
            for index in 1..MAX_PROTECTION_PINS {
                let event_id = format!("boundary-pin-{index:04}");
                insert
                    .execute(params![
                        history_identity,
                        SOURCE,
                        SESSION,
                        TURN,
                        event_id,
                        vec![0u8; 32],
                    ])
                    .expect("insert boundary pin");
            }
            drop(insert);
            transaction.commit().expect("commit boundary pins");
        }
        fixture
            .ledger
            .create_task(Some(&anchor), "task at pin boundary", "")
            .expect("create task linked to evidence scope");

        let transaction = sidecar.transaction().expect("begin protection input read");
        let inputs = load_protection_inputs(
            &transaction,
            &fixture.ledger.protection_binding(),
            &history_identity,
        )
        .expect("max pins plus one task reference is within the bounds");
        assert_eq!(inputs.pins.len(), MAX_PROTECTION_PINS);
        assert_eq!(inputs.scope_references.len(), 1);
        assert_eq!(inputs.exact_references.len(), MAX_PROTECTION_PINS);
        assert_eq!(inputs.reference_count(), MAX_PROTECTION_PINS + 1);
    }

    #[test]
    fn v2_e07_inspect_reports_missing_active_targets_as_dangling() {
        let mut fixture = fixture();
        fixture.admit_event("stale-hot-event", 42);
        fixture.admit_event("stale-archive-event", 43);
        let archive_block = fixture.archive_event("stale-archive-event", 43);
        let anchor = event_anchor();
        let task = fixture
            .ledger
            .create_task(Some(&anchor), "task with stale evidence targets", "")
            .expect("create task linked to evidence scope");
        let hot_proof = fixture_proof(SOURCE, SESSION, TURN, "stale-hot-event", 42);
        let archive_proof = fixture_proof(SOURCE, SESSION, TURN, "stale-archive-event", 43);
        add_decision_with_proof(&fixture.ledger, task.id, task.revision, Some(&hot_proof));
        let task = fixture
            .ledger
            .task(task.id)
            .expect("read updated task")
            .expect("task exists");
        add_decision_with_proof(
            &fixture.ledger,
            task.id,
            task.revision,
            Some(&archive_proof),
        );

        let before = inspect_saved_task_evidence(&fixture.ledger, &fixture.connection, task.id)
            .expect("inspect live task evidence")
            .expect("task exists");
        assert_eq!(before.references.len(), 3);
        assert_eq!(before.dangling_reference_count, 0);
        let scope = before
            .references
            .iter()
            .find(|reference| matches!(reference.origin, ReferenceOrigin::TaskAnchor { .. }))
            .expect("scope reference is reported");
        assert_eq!(scope.availability, EvidenceAvailability::HotAndArchive);
        let hot = before
            .references
            .iter()
            .find(|reference| reference.event_id.as_deref() == Some("stale-hot-event"))
            .expect("hot decision reference is reported");
        assert_eq!(hot.availability, EvidenceAvailability::Hot);
        let archive = before
            .references
            .iter()
            .find(|reference| reference.event_id.as_deref() == Some("stale-archive-event"))
            .expect("archive decision reference is reported");
        assert_eq!(archive.availability, EvidenceAvailability::Archive);

        assert_eq!(
            fixture
                .connection
                .execute(
                    "DELETE FROM agenturm_observations WHERE event_id = ?1 AND revision = 0",
                    ["stale-hot-event"],
                )
                .expect("delete retained hot observation behind active locator"),
            1
        );
        fixture
            .connection
            .execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("allow simulated missing archive block behind active locator");
        assert_eq!(
            fixture
                .connection
                .execute(
                    "DELETE FROM agenturm_evidence_blocks WHERE block_id = ?1",
                    [archive_block],
                )
                .expect("delete archive block behind active locator"),
            1
        );
        fixture
            .connection
            .execute_batch("PRAGMA foreign_keys = ON;")
            .expect("restore fixture foreign keys");

        let after = inspect_saved_task_evidence(&fixture.ledger, &fixture.connection, task.id)
            .expect("inspect task with stale active locators")
            .expect("task exists");
        assert_eq!(after.references.len(), 3);
        assert_eq!(after.dangling_reference_count, 3);
        assert!(after.references.iter().all(|reference| {
            reference.availability == EvidenceAvailability::Unavailable && reference.dangling
        }));
    }

    #[test]
    fn v2_e07_decision_proofs_protect_hot_and_archived_evidence() {
        let mut fixture = fixture();
        fixture.admit_event("decision-proof-hot", 42);
        fixture.admit_event("decision-proof-archive", 43);
        let archive_block = fixture.archive_event("decision-proof-archive", 43);
        let anchor = event_anchor();
        initialize_protection_sidecar(&fixture, &anchor, "decision-proof-hot");
        let task = fixture
            .ledger
            .create_task(None, "task with decision evidence proofs", "")
            .expect("create task");
        let hot_proof = fixture_proof(SOURCE, SESSION, TURN, "decision-proof-hot", 42);
        let archive_proof = fixture_proof(SOURCE, SESSION, TURN, "decision-proof-archive", 43);
        add_decision_with_proof(&fixture.ledger, task.id, task.revision, Some(&hot_proof));
        let task = fixture
            .ledger
            .task(task.id)
            .expect("read updated task")
            .expect("task exists");
        add_decision_with_proof(
            &fixture.ledger,
            task.id,
            task.revision,
            Some(&archive_proof),
        );

        let report = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("maintenance with valid decision proofs");
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(report.removed_archive_blocks, 0);
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(report.deferred_protected_archive_blocks, 1);
        assert_eq!(report.accounting.hot_records, 1);
        assert_eq!(report.accounting.archive_blocks, 1);
        assert!(report.dangling_references.is_empty());
        assert_eq!(fixture.observation_count("decision-proof-hot"), 1);
        assert!(fixture.block_exists(archive_block));
    }

    #[test]
    fn v2_e07_native_continuity_proofs_protect_hot_and_archived_evidence() {
        let mut fixture = fixture();
        fixture.admit_event("native-continuity-hot", 42);
        fixture.admit_event("native-continuity-archive", 43);
        let archive_block = fixture.archive_event("native-continuity-archive", 43);
        let anchor = event_anchor();
        initialize_protection_sidecar(&fixture, &anchor, "native-continuity-hot");
        let task = fixture
            .ledger
            .create_task(None, "task with native continuity proofs", "")
            .expect("create task");
        let hot_approval = TaskDraftApproval {
            draft_sha256: "a".repeat(64),
            source: ApprovedTaskSource::Native(fixture_proof(
                SOURCE,
                SESSION,
                TURN,
                "native-continuity-hot",
                42,
            )),
            continuation: "continue approved hot work".to_owned(),
        };
        let (task, _) = fixture
            .ledger
            .approve_draft_for_existing_task(task.id, task.revision, &hot_approval)
            .expect("approve native hot continuity")
            .expect("task exists");
        let archive_approval = TaskDraftApproval {
            draft_sha256: "b".repeat(64),
            source: ApprovedTaskSource::Native(fixture_proof(
                SOURCE,
                SESSION,
                TURN,
                "native-continuity-archive",
                43,
            )),
            continuation: "continue approved archived work".to_owned(),
        };
        let (task, _) = fixture
            .ledger
            .approve_draft_for_existing_task(task.id, task.revision, &archive_approval)
            .expect("approve native archive continuity")
            .expect("task exists");
        assert!(
            fixture
                .ledger
                .unlink_task(task.id, &anchor)
                .expect("unlink task scope so continuity proofs protect alone")
        );

        let inspected = inspect_saved_task_evidence(&fixture.ledger, &fixture.connection, task.id)
            .expect("inspect native continuity references")
            .expect("task exists");
        assert_eq!(inspected.references.len(), 2);
        assert_eq!(inspected.dangling_reference_count, 0);
        assert!(inspected.references.iter().all(|reference| {
            matches!(reference.origin, ReferenceOrigin::TaskContinuity { .. })
        }));

        let report = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("maintenance with valid native continuity proofs");
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(report.removed_archive_blocks, 0);
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(report.deferred_protected_archive_blocks, 1);
        assert_eq!(report.accounting.hot_records, 1);
        assert_eq!(report.accounting.archive_blocks, 1);
        assert!(report.dangling_references.is_empty());
        assert_eq!(fixture.observation_count("native-continuity-hot"), 1);
        assert!(fixture.block_exists(archive_block));
    }

    #[test]
    fn v2_e07_legacy_continuity_fails_closed_without_losing_evidence() {
        let mut fixture = fixture();
        fixture.admit_event("legacy-protected-event", 42);
        fixture.admit_event("legacy-archive-event", 43);
        let archive_block = fixture.archive_event("legacy-archive-event", 43);
        fixture.admit_event("legacy-unrelated-event", 44);
        let anchor = event_anchor();
        initialize_protection_sidecar(&fixture, &anchor, "legacy-protected-event");
        let task = fixture
            .ledger
            .create_task(None, "task with legacy continuity proof", "")
            .expect("create task");
        let run_id = "b".repeat(32);
        let legacy_proof = LegacyTaskSourceProof {
            endpoint: "127.0.0.1:1".parse().expect("legacy endpoint"),
            scope: LegacyTaskScope {
                receiver: "a".repeat(32),
                producer: "legacy".to_owned(),
                agent_id: String::new(),
                session_id: "legacy-session".to_owned(),
                run_id: run_id.clone(),
                turn_id: String::new(),
            },
            occurrence: LegacyTaskOccurrence {
                id: None,
                source_id: "legacy-source".to_owned(),
                trace_id: Some(run_id),
                span_id: None,
                turn_id: None,
                time_unix_nano: 1,
                authority: Default::default(),
            },
            capture_sha256: "c".repeat(64),
            event_sha256: "d".repeat(64),
            excerpt_sha256: "e".repeat(64),
        };
        let approval = TaskDraftApproval {
            draft_sha256: "f".repeat(64),
            source: ApprovedTaskSource::Python(Box::new(legacy_proof)),
            continuation: "continue legacy approved work".to_owned(),
        };
        fixture
            .ledger
            .approve_draft_for_existing_task(task.id, task.revision, &approval)
            .expect("approve legacy continuity")
            .expect("task exists");

        let error = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect_err("legacy continuity must fail closed for the whole workspace");
        assert!(matches!(
            error,
            ProtectionError::UnresolvedProtection(message)
                if message.contains("legacy task continuity")
        ));
        assert_eq!(fixture.observation_count("legacy-protected-event"), 1);
        assert_eq!(fixture.observation_count("legacy-unrelated-event"), 1);
        assert!(fixture.block_exists(archive_block));

        let inspect_error =
            inspect_saved_task_evidence(&fixture.ledger, &fixture.connection, task.id)
                .expect_err("legacy continuity report must fail closed");
        assert!(matches!(
            inspect_error,
            ProtectionError::UnresolvedProtection(message)
                if message.contains("legacy task continuity")
        ));
    }

    #[test]
    fn v2_e07_archive_does_not_remove_pins_or_unprotect_evidence() {
        let mut fixture = fixture();
        fixture.admit_event("archival-event", 42);
        let anchor = event_anchor();
        let pin = pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "archival-event",
            0,
        )
        .expect("pin event");
        let task = fixture
            .ledger
            .create_task(None, "archive me", "")
            .expect("create task");
        let archived = fixture
            .ledger
            .set_task_archived(task.id, true, Some(task.revision))
            .expect("archive task")
            .expect("task exists");
        assert!(archived.archived);
        assert_eq!(
            list_evidence_pins(&fixture.ledger, &fixture.connection)
                .unwrap()
                .len(),
            1
        );

        let report = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("run maintenance after task archival");
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(fixture.observation_count("archival-event"), 1);
        let pins = list_evidence_pins(&fixture.ledger, &fixture.connection).unwrap();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].pin_id, pin.pin_id);
        let still_saved = fixture
            .ledger
            .task(task.id)
            .expect("read archived task after maintenance")
            .expect("archived user task is never deleted");
        assert!(still_saved.archived);
        assert_eq!(still_saved.title, "archive me");
    }

    #[test]
    fn v2_e07_unpin_is_eligible_only_on_subsequent_maintenance() {
        let mut fixture = fixture();
        fixture.admit_event("unpin-hot-event", 42);
        fixture.admit_event("unpin-archive-event", 43);
        let archive_block = fixture.archive_event("unpin-archive-event", 43);
        let anchor = event_anchor();
        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "unpin-hot-event",
            0,
        )
        .expect("pin hot");
        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "unpin-archive-event",
            0,
        )
        .expect("pin archive");

        let first = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("first maintenance");
        assert_eq!(first.removed_hot_records, 0);
        assert_eq!(first.removed_archive_blocks, 0);
        assert_eq!(fixture.observation_count("unpin-hot-event"), 1);
        assert!(fixture.block_exists(archive_block));

        assert!(
            unpin_evidence(
                &fixture.ledger,
                &fixture.connection,
                &anchor,
                "unpin-hot-event",
                0
            )
            .expect("unpin hot")
        );
        assert!(
            unpin_evidence(
                &fixture.ledger,
                &fixture.connection,
                &anchor,
                "unpin-archive-event",
                0,
            )
            .expect("unpin archive")
        );
        assert!(
            !unpin_evidence(
                &fixture.ledger,
                &fixture.connection,
                &anchor,
                "unpin-hot-event",
                0,
            )
            .expect("repeat unpin is false")
        );
        assert_eq!(fixture.observation_count("unpin-hot-event"), 1);
        assert!(fixture.block_exists(archive_block));
        assert!(
            list_evidence_pins(&fixture.ledger, &fixture.connection)
                .unwrap()
                .is_empty()
        );

        let second = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("second maintenance");
        assert_eq!(second.removed_hot_records, 1);
        assert_eq!(second.removed_archive_blocks, 1);
        assert_eq!(fixture.observation_count("unpin-hot-event"), 0);
        assert!(!fixture.block_exists(archive_block));
        assert_eq!(
            fixture.locator_state("unpin-hot-event", 0),
            LocatorState::Retired
        );
        assert_eq!(
            fixture.locator_state("unpin-archive-event", 0),
            LocatorState::Retired
        );
    }

    #[test]
    fn v2_e07_saved_task_reference_closes_over_evidence_and_blocks() {
        let mut fixture = fixture();
        fixture.admit_event("task-ref-hot", 42);
        fixture.admit_event("task-ref-archive", 43);
        let archive_block = fixture.archive_event("task-ref-archive", 43);
        let anchor = event_anchor();
        let task = fixture
            .ledger
            .create_task(Some(&anchor), "task with evidence references", "")
            .expect("create task linked to evidence scope");
        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &anchor,
            "task-ref-hot",
            0,
        )
        .expect("initialize protection ledger");
        assert!(
            unpin_evidence(
                &fixture.ledger,
                &fixture.connection,
                &anchor,
                "task-ref-hot",
                0,
            )
            .expect("remove explicit pin so task link alone protects")
        );

        let report = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect("maintenance with task scope reference");
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(report.removed_archive_blocks, 0);
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(report.deferred_protected_archive_blocks, 1);
        assert_eq!(report.accounting.hot_records, 1);
        assert_eq!(report.accounting.archive_blocks, 1);
        assert!(report.dangling_references.is_empty());
        assert_eq!(fixture.observation_count("task-ref-hot"), 1);
        assert!(fixture.block_exists(archive_block));

        assert!(
            fixture
                .ledger
                .unlink_task(task.id, &anchor)
                .expect("unlink task reference")
        );
        let after_unlink =
            run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
                .expect("maintenance after unlink");
        assert_eq!(after_unlink.removed_hot_records, 1);
        assert_eq!(after_unlink.removed_archive_blocks, 1);
        assert_eq!(fixture.observation_count("task-ref-hot"), 0);
        assert!(!fixture.block_exists(archive_block));
        assert!(
            fixture
                .ledger
                .task(task.id)
                .expect("read task after evidence cleanup")
                .is_some()
        );
    }

    #[test]
    fn v2_e07_race_new_pin_cannot_lose_evidence_to_cleanup() {
        let mut fixture = fixture();
        fixture.admit_event("race-event", 42);
        race_hook::arm(SOURCE, SESSION, "race-event");

        let pin_path = fixture.compact_path.clone();
        let pin_handle = thread::spawn(move || {
            let ledger = WorkspaceLedger::open_with_history(
                &pin_path,
                CompactVerifier {
                    path: pin_path.clone(),
                },
            )
            .expect("open racing pin ledger");
            let compact = open_compact_secondary(&pin_path);
            pin_evidence(&ledger, &compact, &event_anchor(), "race-event", 0)
        });

        assert!(
            race_hook::wait_until_entered(Duration::from_secs(10)),
            "pin must reach its post-insert coordination point"
        );

        let cleanup_path = fixture.compact_path.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let cleanup_handle = thread::spawn(move || {
            let ledger = WorkspaceLedger::open_with_history(
                &cleanup_path,
                CompactVerifier {
                    path: cleanup_path.clone(),
                },
            )
            .expect("open racing cleanup ledger");
            let mut compact = open_compact_secondary(&cleanup_path);
            let _ = started_tx.send(());
            let report = run_protection_maintenance(&ledger, &mut compact, 1000);
            let _ = done_tx.send(());
            report
        });

        started_rx.recv().expect("cleanup started");
        thread::sleep(Duration::from_millis(50));
        assert!(
            done_rx.try_recv().is_err(),
            "cleanup must remain serialized behind the uncommitted pin"
        );
        race_hook::release();

        pin_handle
            .join()
            .expect("join pin thread")
            .expect("pin succeeds");
        let report = cleanup_handle
            .join()
            .expect("join cleanup thread")
            .expect("cleanup succeeds");
        assert_eq!(report.removed_hot_records, 0);
        assert_eq!(report.deferred_protected_hot_records, 1);
        assert_eq!(fixture.observation_count("race-event"), 1);
        assert_eq!(fixture.locator_state("race-event", 0), LocatorState::Hot);
        assert_eq!(
            list_evidence_pins(&fixture.ledger, &fixture.connection)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn v2_e07_sidecar_missing_or_mismatched_ledger_fails_closed() {
        let mut fixture = fixture();
        fixture.admit_event("sidecar-event", 42);

        let missing = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect_err("missing sidecar must fail closed");
        assert!(matches!(missing, ProtectionError::MissingWorkspaceLedger));
        assert_eq!(fixture.observation_count("sidecar-event"), 1);

        fixture
            .ledger
            .create_task(None, "task without protection tables", "")
            .expect("create workspace sidecar");
        assert_eq!(sidecar_count(&fixture.compact_path), 0);
        let absent_tables =
            run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
                .expect_err("sidecar without protection metadata must fail closed");
        assert!(matches!(
            absent_tables,
            ProtectionError::UnrecognizedLedger(_)
        ));
        assert_eq!(fixture.observation_count("sidecar-event"), 1);

        pin_evidence(
            &fixture.ledger,
            &fixture.connection,
            &event_anchor(),
            "sidecar-event",
            0,
        )
        .expect("create protection metadata with pin");
        let sidecar = fixture.sidecar_connection();
        sidecar
            .execute(
                "UPDATE agenturm_e07_protection_meta
                 SET history_identity = ?1 WHERE singleton = 1",
                ["ffffffffffffffffffffffffffffffff"],
            )
            .expect("tamper protection identity");
        drop(sidecar);

        let mismatched = run_protection_maintenance(&fixture.ledger, &mut fixture.connection, 1000)
            .expect_err("mismatched protection identity must fail closed");
        assert!(matches!(mismatched, ProtectionError::UnrecognizedLedger(_)));
        assert_eq!(fixture.observation_count("sidecar-event"), 1);
        assert_eq!(fixture.locator_state("sidecar-event", 0), LocatorState::Hot);
    }
}
