//! D11 prototype: owner-and-time range directory over immutable archive blocks.
//!
//! Test-only synthetic prototype. The sparse directory has one entry per
//! immutable block, carrying its exact owner, access-domain grant binding,
//! external-order low/high tuple and snapshot coverage. Historical time
//! navigation seeks block ranges per authorized owner and lazily merges hot
//! rows with decoded block heads; exact replay lookup stays on a separate
//! primary-key table. No production wiring, schema migration or live data is
//! performed by this module.

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Display, Formatter};

use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation, ObservationIdentity,
    ObservationKind, ObservationPage, ObservationPosition, ObservationScope, ReadSnapshot,
};
use agenturm_sqlite_metrics::{
    PagerPageScope, PagerProgressGuard, StatementVmBudget, StatementVmScope,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use sha2::{Digest, Sha256};

use crate::content_grant::ContentGrantScope;
use crate::evidence_blocks::{
    self, EvidenceBlockError, EvidenceOwner, EvidenceRecord, MAX_ACCESS_DOMAIN_BYTES,
    MAX_SESSION_ID_BYTES, MAX_SOURCE_ID_BYTES,
};
use crate::evidence_codec::{
    self, MAX_BLOCK_RECORDS, MAX_BLOCK_UNCOMPRESSED_BYTES, MAX_RECORD_BYTES,
};
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::v2_receipts;

#[cfg(test)]
#[path = "../tiered_history.rs"]
mod tiered_history;

pub(crate) const MAX_AUTHORIZED_OWNERS: usize = 256;
pub(crate) const MAX_EVENT_ID_BYTES: usize = 256;
pub(crate) const MAX_IDENTITY_BYTES: usize = 512;
pub(crate) const MAX_KIND_JSON_BYTES: usize = 128 * 1024;

/// Pinned measured ceilings from owner-approval-2026-12-22. A measured
/// ceiling is not a hard runtime bound for pager acquisitions.
pub(crate) const PINNED_SPARSE_LOCATOR_LIMIT: usize = 536;
pub(crate) const PINNED_CONTINUOUS_LOCATOR_LIMIT: usize = 136;
pub(crate) const PINNED_SPARSE_VM_STEPS: u64 = 65_536;
pub(crate) const PINNED_CONTINUOUS_VM_STEPS: u64 = 65_536;
pub(crate) const PINNED_SPARSE_PAGER_LIMIT: u64 = 4_096;
pub(crate) const PINNED_CONTINUOUS_PAGER_LIMIT: u64 = 2_048;

#[derive(Debug)]
pub(crate) enum D11Error {
    Invalid(&'static str),
    Corrupt(&'static str),
    Denied(&'static str),
    GrantChanged,
    UnsafeResume(&'static str),
    SnapshotNotCovered(&'static str),
    OverlapFanoutExceeded { limit: usize },
    BudgetIncomplete,
    Metrics(String),
    Evidence(String),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
}

impl Display for D11Error {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid D11 input: {message}"),
            Self::Corrupt(message) => write!(formatter, "corrupt D11 archive: {message}"),
            Self::Denied(message) => write!(formatter, "authorization denied: {message}"),
            Self::GrantChanged => formatter.write_str("grant changed or revoked"),
            Self::UnsafeResume(message) => write!(formatter, "unsafe continuation: {message}"),
            Self::SnapshotNotCovered(message) => {
                write!(formatter, "snapshot not covered by directory: {message}")
            }
            Self::OverlapFanoutExceeded { limit } => {
                write!(formatter, "overlap block fan-out exceeds bound {limit}")
            }
            Self::BudgetIncomplete => formatter.write_str("bounded read stopped before completion"),
            Self::Metrics(message) => write!(formatter, "sqlite metrics failed: {message}"),
            Self::Evidence(message) => write!(formatter, "evidence block failed: {message}"),
            Self::Sqlite(error) => write!(formatter, "sqlite failed: {error}"),
            Self::Serialization(error) => write!(formatter, "serialization failed: {error}"),
        }
    }
}

impl std::error::Error for D11Error {}

impl From<rusqlite::Error> for D11Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for D11Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<EvidenceBlockError> for D11Error {
    fn from(error: EvidenceBlockError) -> Self {
        match error {
            EvidenceBlockError::StatementBudgetExceeded => Self::BudgetIncomplete,
            other => Self::Evidence(other.to_string()),
        }
    }
}

/// Test-only schema for the D11 range prototype. The directory is sparse:
/// exactly one row per archive block, never one per event. Exact replay lives
/// in its own keyed table and the revisions table intentionally stores no
/// observed timestamp, so there is no per-event historical time index.
pub(crate) const D11_SCHEMA: &str = r#"
CREATE TABLE d11_sources (
    source_key INTEGER PRIMARY KEY CHECK (source_key > 0),
    source_id TEXT NOT NULL UNIQUE COLLATE BINARY
        CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96)
) WITHOUT ROWID;

CREATE TABLE d11_grants (
    grant_binding BLOB PRIMARY KEY
        CHECK (typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    access_domain TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    source_key INTEGER NOT NULL REFERENCES d11_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    session_id TEXT COLLATE BINARY
        CHECK (session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    kind TEXT NOT NULL CHECK (length(CAST(kind AS BLOB)) >= 1),
    source_fingerprint BLOB NOT NULL
        CHECK (typeof(source_fingerprint) = 'blob' AND length(source_fingerprint) = 32),
    epoch INTEGER NOT NULL CHECK (epoch > 0),
    nonce BLOB NOT NULL CHECK (typeof(nonce) = 'blob' AND length(nonce) = 16),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1))
) WITHOUT ROWID;

CREATE INDEX d11_grants_owner
    ON d11_grants (source_id, session_id, access_domain, enabled);

CREATE TABLE d11_directory (
    block_id INTEGER PRIMARY KEY REFERENCES agenturm_evidence_blocks(block_id),
    source_key INTEGER NOT NULL REFERENCES d11_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY,
    session_id TEXT COLLATE BINARY,
    access_domain TEXT NOT NULL COLLATE BINARY,
    grant_binding BLOB NOT NULL
        CHECK (typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    low_observed_at_unix_ns INTEGER NOT NULL CHECK (low_observed_at_unix_ns >= 0),
    low_event_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(low_event_id AS BLOB)) BETWEEN 1 AND 256),
    low_revision INTEGER NOT NULL CHECK (low_revision BETWEEN 0 AND 4294967295),
    high_observed_at_unix_ns INTEGER NOT NULL CHECK (high_observed_at_unix_ns >= 0),
    high_event_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(high_event_id AS BLOB)) BETWEEN 1 AND 256),
    high_revision INTEGER NOT NULL CHECK (high_revision BETWEEN 0 AND 4294967295),
    min_history_sequence INTEGER NOT NULL CHECK (min_history_sequence > 0),
    max_history_sequence INTEGER NOT NULL CHECK (max_history_sequence >= min_history_sequence),
    snapshot_coverage_watermark INTEGER NOT NULL
        CHECK (snapshot_coverage_watermark >= max_history_sequence)
) WITHOUT ROWID;

CREATE INDEX d11_directory_owner_high
    ON d11_directory (
        source_key, source_id, session_id, access_domain, grant_binding,
        high_observed_at_unix_ns DESC, high_event_id COLLATE BINARY DESC,
        high_revision DESC, block_id DESC
    );

CREATE INDEX d11_directory_owner_low
    ON d11_directory (
        source_key, source_id, session_id, access_domain, grant_binding,
        low_observed_at_unix_ns DESC, low_event_id COLLATE BINARY DESC,
        low_revision DESC, block_id DESC
    );

CREATE TABLE d11_hot_rows (
    source_key INTEGER NOT NULL REFERENCES d11_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY,
    session_id TEXT COLLATE BINARY,
    access_domain TEXT NOT NULL COLLATE BINARY,
    grant_binding BLOB NOT NULL
        CHECK (typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
    history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    record_digest BLOB NOT NULL
        CHECK (typeof(record_digest) = 'blob' AND length(record_digest) = 32),
    state TEXT NOT NULL CHECK (state IN ('live', 'tombstone')),
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    envelope BLOB NOT NULL
        CHECK (typeof(envelope) = 'blob' AND length(envelope) BETWEEN 1 AND 262139),
    PRIMARY KEY (source_key, event_id, revision)
) WITHOUT ROWID;

CREATE INDEX d11_hot_owner_time
    ON d11_hot_rows (
        source_key, source_id, session_id, access_domain, grant_binding,
        observed_at_unix_ns DESC, event_id COLLATE BINARY DESC, revision DESC
    );

CREATE TABLE d11_revisions (
    source_key INTEGER NOT NULL REFERENCES d11_sources(source_key),
    event_id TEXT NOT NULL COLLATE BINARY,
    revision INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
    history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
    PRIMARY KEY (source_key, event_id, revision)
) WITHOUT ROWID;

CREATE TABLE d11_exact_replay (
    grant_binding BLOB NOT NULL
        CHECK (typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    source_key INTEGER NOT NULL REFERENCES d11_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY,
    session_id TEXT COLLATE BINARY
        CHECK (session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    access_domain TEXT NOT NULL COLLATE BINARY
        CHECK (length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    event_id TEXT NOT NULL COLLATE BINARY,
    revision INTEGER NOT NULL CHECK (revision BETWEEN 0 AND 4294967295),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    record_digest BLOB
        CHECK (record_digest IS NULL OR
               (typeof(record_digest) = 'blob' AND length(record_digest) = 32)),
    state TEXT NOT NULL CHECK (state IN ('hot', 'archive', 'retired')),
    block_id INTEGER REFERENCES agenturm_evidence_blocks(block_id),
    record_ordinal INTEGER CHECK (record_ordinal IS NULL OR
                                  record_ordinal BETWEEN 0 AND 127),
    PRIMARY KEY (grant_binding, event_id, revision),
    UNIQUE (grant_binding, event_digest, revision),
    UNIQUE (block_id, record_ordinal),
    CHECK (
        (state = 'archive' AND block_id IS NOT NULL AND record_ordinal IS NOT NULL
            AND record_digest IS NOT NULL)
        OR (state = 'hot' AND block_id IS NULL AND record_ordinal IS NULL
            AND record_digest IS NOT NULL)
        OR (state = 'retired' AND block_id IS NULL AND record_ordinal IS NULL)
    )
) WITHOUT ROWID;

CREATE TABLE d11_meta (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    coverage_watermark INTEGER NOT NULL CHECK (coverage_watermark >= 0)
) WITHOUT ROWID;

INSERT INTO d11_meta (singleton, coverage_watermark) VALUES (1, 0);
"#;

pub(crate) fn initialize_d11_schema(connection: &Connection) -> Result<(), D11Error> {
    connection.execute_batch(evidence_blocks::SCHEMA_FRAGMENT)?;
    connection.execute_batch(D11_SCHEMA)?;
    Ok(())
}

pub(crate) fn register_d11_source(
    connection: &Connection,
    source_key: i64,
    source_id: &str,
) -> Result<(), D11Error> {
    if source_key <= 0 {
        return Err(D11Error::Invalid("source_key is not positive"));
    }
    validate_source_id(source_id)?;
    connection.execute(
        "INSERT INTO d11_sources (source_key, source_id) VALUES (?1, ?2)",
        params![source_key, source_id],
    )?;
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RangeGrantHandle {
    pub(crate) source_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) kind: crate::content_grant::ContentKind,
    pub(crate) source_fingerprint: [u8; 32],
    pub(crate) epoch: i64,
    pub(crate) nonce: [u8; 16],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RangeGrantAuth {
    pub(crate) owner: EvidenceOwner,
    pub(crate) source_key: i64,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) source_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) access_domain: String,
}

fn content_kind_name(kind: crate::content_grant::ContentKind) -> Result<String, D11Error> {
    let value = serde_json::to_value(kind)?;
    value.as_str().map(str::to_owned).ok_or(D11Error::Invalid(
        "content kind serialization is not a string",
    ))
}

fn sha256_update_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn derive_access_domain(source_fingerprint: [u8; 32], epoch: i64, nonce: [u8; 16]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-content-approval/1");
    hash.update(source_fingerprint);
    hash.update(epoch.to_be_bytes());
    hash.update(nonce);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn derive_grant_binding(
    kind_name: &str,
    source_id: &str,
    session_id: Option<&str>,
    source_fingerprint: [u8; 32],
    epoch: i64,
    nonce: [u8; 16],
    access_domain: &str,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-v2-d11-range-grant/1\0");
    sha256_update_field(&mut hash, kind_name.as_bytes());
    sha256_update_field(&mut hash, source_id.as_bytes());
    match session_id {
        Some(session) => {
            hash.update([1u8]);
            sha256_update_field(&mut hash, session.as_bytes());
        }
        None => hash.update([0u8]),
    }
    hash.update(source_fingerprint);
    hash.update(epoch.to_be_bytes());
    hash.update(nonce);
    sha256_update_field(&mut hash, access_domain.as_bytes());
    hash.finalize().into()
}

fn grant_handle_binding(handle: &RangeGrantHandle) -> Result<(String, [u8; 32]), D11Error> {
    if handle.epoch <= 0 {
        return Err(D11Error::Invalid("grant epoch is not positive"));
    }
    validate_source_id(&handle.source_id)?;
    validate_optional_identifier(
        "session_id",
        handle.session_id.as_deref(),
        MAX_SESSION_ID_BYTES,
    )?;
    let kind_name = content_kind_name(handle.kind)?;
    let access_domain = derive_access_domain(handle.source_fingerprint, handle.epoch, handle.nonce);
    let binding = derive_grant_binding(
        &kind_name,
        &handle.source_id,
        handle.session_id.as_deref(),
        handle.source_fingerprint,
        handle.epoch,
        handle.nonce,
        &access_domain,
    );
    Ok((access_domain, binding))
}

pub(crate) fn persist_range_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
    session_id: Option<String>,
    epoch: i64,
    nonce: [u8; 16],
) -> Result<RangeGrantHandle, D11Error> {
    if epoch <= 0 {
        return Err(D11Error::Invalid("grant epoch is not positive"));
    }
    validate_optional_identifier("session_id", session_id.as_deref(), MAX_SESSION_ID_BYTES)?;
    let source_id = scope.source_id().as_str().to_owned();
    validate_source_id(&source_id)?;
    let kind = scope.kind();
    let kind_name = content_kind_name(kind)?;
    let source_fingerprint = scope.source_fingerprint();
    let access_domain = derive_access_domain(source_fingerprint, epoch, nonce);
    let grant_binding = derive_grant_binding(
        &kind_name,
        &source_id,
        session_id.as_deref(),
        source_fingerprint,
        epoch,
        nonce,
        &access_domain,
    );
    let source_key: i64 = connection
        .query_row(
            "SELECT source_key FROM d11_sources WHERE source_id = ?1",
            [&source_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(D11Error::Invalid("grant source is not registered"))?;
    connection.execute(
        "INSERT INTO d11_grants
         (grant_binding, access_domain, source_key, source_id, session_id, kind,
          source_fingerprint, epoch, nonce, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)
         ON CONFLICT(grant_binding) DO UPDATE SET enabled = 1",
        params![
            grant_binding.as_slice(),
            access_domain,
            source_key,
            source_id,
            session_id,
            kind_name,
            source_fingerprint.as_slice(),
            epoch,
            nonce.as_slice(),
        ],
    )?;
    Ok(RangeGrantHandle {
        source_id,
        session_id,
        kind,
        source_fingerprint,
        epoch,
        nonce,
    })
}

pub(crate) fn revoke_range_grant(
    connection: &Connection,
    handle: &RangeGrantHandle,
) -> Result<(), D11Error> {
    let (_, binding) = grant_handle_binding(handle)?;
    let changed = connection.execute(
        "UPDATE d11_grants SET enabled = 0 WHERE grant_binding = ?1 AND enabled = 1",
        [binding.as_slice()],
    )?;
    if changed != 1 {
        return Err(D11Error::GrantChanged);
    }
    Ok(())
}

pub(crate) fn authenticate_range_grant(
    connection: &Connection,
    handle: &RangeGrantHandle,
) -> Result<RangeGrantAuth, D11Error> {
    let (access_domain, binding) = grant_handle_binding(handle)?;
    let kind_name = content_kind_name(handle.kind)?;
    type StoredGrant = (i64, Vec<u8>, i64, Vec<u8>, String, i64);
    let stored: Option<StoredGrant> = connection
        .query_row(
            "SELECT source_key, source_fingerprint, epoch, nonce, access_domain, enabled
             FROM d11_grants
             WHERE grant_binding = ?1 AND source_id = ?2 AND session_id IS ?3
               AND kind = ?4 AND access_domain = ?5",
            params![
                binding.as_slice(),
                handle.source_id,
                handle.session_id,
                kind_name,
                access_domain
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((source_key, fingerprint, epoch, nonce, stored_domain, enabled)) = stored else {
        return Err(D11Error::GrantChanged);
    };
    if enabled != 1
        || source_key <= 0
        || fingerprint.as_slice() != handle.source_fingerprint
        || epoch != handle.epoch
        || nonce.as_slice() != handle.nonce
        || stored_domain != access_domain
    {
        return Err(D11Error::GrantChanged);
    }
    let owner = EvidenceOwner::new(
        handle.source_id.clone(),
        handle.session_id.clone(),
        access_domain.clone(),
    )
    .map_err(|_| D11Error::Invalid("invalid authenticated owner"))?;
    Ok(RangeGrantAuth {
        owner,
        source_key,
        grant_binding: binding,
        source_id: handle.source_id.clone(),
        session_id: handle.session_id.clone(),
        access_domain,
    })
}

fn validate_source_id(value: &str) -> Result<(), D11Error> {
    if value.is_empty()
        || value.len() > MAX_SOURCE_ID_BYTES
        || value.contains('\0')
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'/' | b'-')
        })
    {
        return Err(D11Error::Invalid("source_id is invalid"));
    }
    ExtensionId::parse(value.to_owned()).map_err(|_| D11Error::Invalid("source_id is invalid"))?;
    Ok(())
}

fn validate_identifier(field: &'static str, value: &str, max_bytes: usize) -> Result<(), D11Error> {
    if value.is_empty()
        || value.len() > max_bytes
        || value.contains('\0')
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'/' | b'-')
        })
    {
        return Err(D11Error::Invalid(field));
    }
    Ok(())
}

fn validate_optional_identifier(
    field: &'static str,
    value: Option<&str>,
    max_bytes: usize,
) -> Result<(), D11Error> {
    if let Some(text) = value
        && (text.is_empty() || text.len() > max_bytes || text.contains('\0'))
    {
        return Err(D11Error::Invalid(field));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct D11RecordInput {
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) observed_at_unix_ns: u64,
    pub(crate) history_sequence: u64,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
    pub(crate) operation_id: Option<String>,
    pub(crate) kind: Option<ObservationKind>,
}

impl D11RecordInput {
    pub(crate) fn live(observation: &Observation, history_sequence: u64) -> Self {
        Self {
            event_id: observation.event_id.clone(),
            revision: observation.revision,
            observed_at_unix_ns: observation.observed_at_unix_ns,
            history_sequence,
            worker_id: observation.identity.worker_id.clone(),
            turn_id: observation.identity.turn_id.clone(),
            operation_id: observation.identity.operation_id.clone(),
            kind: Some(observation.kind.clone()),
        }
    }

    pub(crate) fn tombstone(
        event_id: &str,
        revision: u32,
        observed_at_unix_ns: u64,
        history_sequence: u64,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        operation_id: Option<&str>,
    ) -> Self {
        Self {
            event_id: event_id.to_owned(),
            revision,
            observed_at_unix_ns,
            history_sequence,
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: operation_id.map(str::to_owned),
            kind: None,
        }
    }
}

#[derive(Clone, Debug)]
struct BuiltRecord {
    record_bytes: Vec<u8>,
    envelope_bytes: Vec<u8>,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    history_sequence: u64,
    event_digest: [u8; 32],
    record_digest: [u8; 32],
    tombstone: bool,
}

fn tombstone_event_digest(
    source_id: &str,
    event_id: &str,
    revision: u32,
    history_sequence: u64,
    observed_at_unix_ns: u64,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    operation_id: Option<&str>,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-v2-d11-tombstone/1\0");
    sha256_update_field(&mut hash, source_id.as_bytes());
    sha256_update_field(&mut hash, event_id.as_bytes());
    hash.update(revision.to_be_bytes());
    hash.update(history_sequence.to_be_bytes());
    hash.update(observed_at_unix_ns.to_be_bytes());
    for text in [worker_id, turn_id, operation_id] {
        match text {
            Some(value) => {
                hash.update([1u8]);
                sha256_update_field(&mut hash, value.as_bytes());
            }
            None => hash.update([0u8]),
        }
    }
    hash.finalize().into()
}

fn build_record(auth: &RangeGrantAuth, input: &D11RecordInput) -> Result<BuiltRecord, D11Error> {
    validate_identifier("event_id", &input.event_id, MAX_EVENT_ID_BYTES)?;
    validate_optional_identifier("worker_id", input.worker_id.as_deref(), MAX_IDENTITY_BYTES)?;
    validate_optional_identifier("turn_id", input.turn_id.as_deref(), MAX_IDENTITY_BYTES)?;
    validate_optional_identifier(
        "operation_id",
        input.operation_id.as_deref(),
        MAX_IDENTITY_BYTES,
    )?;
    if input.history_sequence == 0 {
        return Err(D11Error::Invalid("history_sequence is not positive"));
    }
    if input.observed_at_unix_ns > i64::MAX as u64 {
        return Err(D11Error::Invalid("observed timestamp exceeds SQLite range"));
    }
    let (flag, event_digest, payload, observation) = match &input.kind {
        Some(kind) => {
            let observation = Observation {
                harness_id: ExtensionId::parse(auth.source_id.clone())
                    .map_err(|_| D11Error::Invalid("source_id is invalid"))?,
                event_id: input.event_id.clone(),
                revision: input.revision,
                identity: ObservationIdentity {
                    scope: if auth.session_id.is_some() {
                        ObservationScope::Session
                    } else {
                        ObservationScope::Source
                    },
                    session_id: auth.session_id.clone(),
                    worker_id: input.worker_id.clone(),
                    turn_id: input.turn_id.clone(),
                    operation_id: input.operation_id.clone(),
                },
                observed_at_unix_ns: input.observed_at_unix_ns,
                kind: kind.clone(),
            };
            let digest = v2_receipts::event_digest(&auth.source_id, &observation)
                .map_err(|_| D11Error::Invalid("event digest failed"))?;
            let digest: [u8; 32] = *digest.as_bytes();
            let payload = serde_json::to_vec(kind)?;
            if payload.len() > MAX_KIND_JSON_BYTES {
                return Err(D11Error::Invalid("kind payload exceeds bound"));
            }
            (1u8, digest, payload, Some(observation))
        }
        None => {
            let digest = tombstone_event_digest(
                &auth.source_id,
                &input.event_id,
                input.revision,
                input.history_sequence,
                input.observed_at_unix_ns,
                input.worker_id.as_deref(),
                input.turn_id.as_deref(),
                input.operation_id.as_deref(),
            );
            (2u8, digest, Vec::new(), None)
        }
    };
    let envelope = EvidenceEnvelopeV4 {
        history_sequence: input.history_sequence,
        observed_at_unix_ns: input.observed_at_unix_ns,
        event_id: input.event_id.clone(),
        revision: input.revision,
        event_digest,
        worker_id: input.worker_id.clone(),
        turn_id: input.turn_id.clone(),
        operation_id: input.operation_id.clone(),
        payload,
    };
    let envelope_bytes = envelope.encode().map_err(|error| {
        D11Error::Corrupt(if error.to_string().is_empty() {
            "envelope"
        } else {
            "envelope encode"
        })
    })?;
    let mut record_bytes = Vec::with_capacity(1 + envelope_bytes.len());
    record_bytes.push(flag);
    record_bytes.extend_from_slice(&envelope_bytes);
    if record_bytes.len() > MAX_RECORD_BYTES {
        return Err(D11Error::Invalid(
            "record exceeds bounded codec record limit",
        ));
    }
    let record_digest: [u8; 32] = Sha256::digest(&record_bytes).into();
    let _ = observation;
    Ok(BuiltRecord {
        record_bytes,
        envelope_bytes,
        event_id: input.event_id.clone(),
        revision: input.revision,
        observed_at_unix_ns: input.observed_at_unix_ns,
        history_sequence: input.history_sequence,
        event_digest,
        record_digest,
        tombstone: flag == 2,
    })
}

fn record_key(observed_at_unix_ns: u64, event_id: &str, revision: u32) -> RecordKey {
    RecordKey {
        observed_at: i64::try_from(observed_at_unix_ns).expect("validated timestamp fits SQLite"),
        event_id: event_id.to_owned(),
        revision: i64::from(revision),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RecordKey {
    observed_at: i64,
    event_id: String,
    revision: i64,
}

impl RecordKey {
    fn cmp_owner(&self, other: &Self) -> Ordering {
        self.observed_at
            .cmp(&other.observed_at)
            .then_with(|| self.event_id.as_bytes().cmp(other.event_id.as_bytes()))
            .then_with(|| self.revision.cmp(&other.revision))
    }

    fn from_sql(
        observed_at: i64,
        event_id: String,
        revision: i64,
        message: &'static str,
    ) -> Result<Self, D11Error> {
        if observed_at < 0 || revision < 0 || revision > u32::MAX as i64 {
            return Err(D11Error::Corrupt(message));
        }
        Ok(Self {
            observed_at,
            event_id,
            revision,
        })
    }
}

#[derive(Clone, Debug)]
enum OwnerBound {
    None,
    BeforeTime(i64),
    ThroughTime(i64),
    BeforeKey(RecordKey),
}

impl OwnerBound {
    fn from_before(owner_source_id: &str, before: Option<&ObservationPosition>) -> Self {
        let Some(before) = before else {
            return Self::None;
        };
        let observed_at = i64::try_from(before.observed_at_unix_ns)
            .expect("validated cursor timestamp fits SQLite");
        match owner_source_id.as_bytes().cmp(before.harness_id.as_bytes()) {
            Ordering::Less => Self::ThroughTime(observed_at),
            Ordering::Equal => Self::BeforeKey(RecordKey {
                observed_at,
                event_id: before.event_id.clone(),
                revision: i64::from(before.revision),
            }),
            Ordering::Greater => Self::BeforeTime(observed_at),
        }
    }

    fn accepts(&self, key: &RecordKey) -> bool {
        match self {
            Self::None => true,
            Self::BeforeTime(time) => key.observed_at < *time,
            Self::ThroughTime(time) => key.observed_at <= *time,
            Self::BeforeKey(bound) => key.cmp_owner(bound) == Ordering::Less,
        }
    }

    fn push_accept_sql(
        &self,
        observed_column: &str,
        event_column: &str,
        revision_column: &str,
        params: &mut Vec<Value>,
    ) -> Option<String> {
        match self {
            Self::None => None,
            Self::BeforeTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} < ?"))
            }
            Self::ThroughTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} <= ?"))
            }
            Self::BeforeKey(key) => {
                params.push(Value::Integer(key.observed_at));
                params.push(Value::Text(key.event_id.clone()));
                params.push(Value::Integer(key.revision));
                Some(format!(
                    "({observed_column}, {event_column} COLLATE BINARY, {revision_column}) < (? COLLATE BINARY, ? COLLATE BINARY, ?)"
                ))
            }
        }
    }

    /// Full-old directory condition: every record in the block is strictly
    /// older than the cursor bound. Blocks at the boundary are handled as
    /// bounded overlap fan-out instead.
    fn push_full_old_sql(
        &self,
        observed_column: &str,
        event_column: &str,
        revision_column: &str,
        params: &mut Vec<Value>,
    ) -> Option<String> {
        match self {
            Self::None => None,
            Self::BeforeTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} < ?"))
            }
            Self::ThroughTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} <= ?"))
            }
            Self::BeforeKey(key) => {
                params.push(Value::Integer(key.observed_at));
                params.push(Value::Text(key.event_id.clone()));
                params.push(Value::Integer(key.revision));
                Some(format!(
                    "({observed_column}, {event_column} COLLATE BINARY, {revision_column}) < (? COLLATE BINARY, ? COLLATE BINARY, ?)"
                ))
            }
        }
    }

    fn push_overlap_low_sql(
        &self,
        observed_column: &str,
        event_column: &str,
        revision_column: &str,
        params: &mut Vec<Value>,
    ) -> Option<String> {
        match self {
            Self::None => None,
            Self::BeforeTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} < ?"))
            }
            Self::ThroughTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} <= ?"))
            }
            Self::BeforeKey(key) => {
                params.push(Value::Integer(key.observed_at));
                params.push(Value::Text(key.event_id.clone()));
                params.push(Value::Integer(key.revision));
                Some(format!(
                    "({observed_column}, {event_column} COLLATE BINARY, {revision_column}) < (? COLLATE BINARY, ? COLLATE BINARY, ?)"
                ))
            }
        }
    }

    fn push_overlap_high_sql(
        &self,
        observed_column: &str,
        event_column: &str,
        revision_column: &str,
        params: &mut Vec<Value>,
    ) -> Option<String> {
        match self {
            Self::None => None,
            Self::BeforeTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} >= ?"))
            }
            Self::ThroughTime(time) => {
                params.push(Value::Integer(*time));
                Some(format!("{observed_column} > ?"))
            }
            Self::BeforeKey(key) => {
                params.push(Value::Integer(key.observed_at));
                params.push(Value::Text(key.event_id.clone()));
                params.push(Value::Integer(key.revision));
                Some(format!(
                    "({observed_column}, {event_column} COLLATE BINARY, {revision_column}) >= (? COLLATE BINARY, ? COLLATE BINARY, ?)"
                ))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct DirectoryEntry {
    block_id: i64,
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    low: RecordKey,
    high: RecordKey,
    min_sequence: u64,
    max_sequence: u64,
    snapshot_coverage_watermark: u64,
}

fn directory_entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DirectoryEntry> {
    let binding: Vec<u8> = row.get(5)?;
    let grant_binding: [u8; 32] = binding.try_into().map_err(|_| {
        rusqlite::Error::InvalidColumnType(
            5,
            "grant_binding".to_owned(),
            rusqlite::types::Type::Blob,
        )
    })?;
    Ok(DirectoryEntry {
        block_id: row.get(0)?,
        source_key: row.get(1)?,
        source_id: row.get(2)?,
        session_id: row.get(3)?,
        access_domain: row.get(4)?,
        grant_binding,
        low: RecordKey {
            observed_at: row.get(6)?,
            event_id: row.get(7)?,
            revision: row.get(8)?,
        },
        high: RecordKey {
            observed_at: row.get(9)?,
            event_id: row.get(10)?,
            revision: row.get(11)?,
        },
        min_sequence: row.get(12)?,
        max_sequence: row.get(13)?,
        snapshot_coverage_watermark: row.get(14)?,
    })
}

const DIRECTORY_SELECT_COLUMNS: &str = "block_id, source_key, source_id, session_id, access_domain, grant_binding, \
     low_observed_at_unix_ns, low_event_id, low_revision, \
     high_observed_at_unix_ns, high_event_id, high_revision, \
     min_history_sequence, max_history_sequence, snapshot_coverage_watermark";

fn validate_directory_entry(entry: &DirectoryEntry, stream: &OwnerStream) -> Result<(), D11Error> {
    if entry.block_id <= 0
        || entry.source_key != stream.source_key
        || entry.source_id != stream.owner.source_id()
        || entry.session_id.as_deref() != stream.owner.session_id()
        || entry.access_domain != stream.owner.access_domain()
        || entry.grant_binding != stream.grant_binding
    {
        return Err(D11Error::Corrupt(
            "directory entry escaped exact owner grant scope",
        ));
    }
    if entry.low.observed_at < 0
        || entry.high.observed_at < entry.low.observed_at
        || entry.low.revision < 0
        || entry.low.revision > u32::MAX as i64
        || entry.high.revision < 0
        || entry.high.revision > u32::MAX as i64
        || entry.min_sequence == 0
        || entry.max_sequence < entry.min_sequence
        || entry.snapshot_coverage_watermark < entry.max_sequence
        || entry.low.cmp_owner(&entry.high) == Ordering::Greater
    {
        return Err(D11Error::Corrupt("directory entry has invalid boundaries"));
    }
    Ok(())
}

fn push_owner_params(
    params: &mut Vec<Value>,
    stream: &OwnerStream,
    include_watermark: Option<i64>,
) {
    params.push(Value::Integer(stream.source_key));
    params.push(Value::Text(stream.owner.source_id().to_owned()));
    match stream.owner.session_id() {
        Some(session) => params.push(Value::Text(session.to_owned())),
        None => params.push(Value::Null),
    }
    params.push(Value::Text(stream.owner.access_domain().to_owned()));
    params.push(Value::Blob(stream.grant_binding.to_vec()));
    if let Some(watermark) = include_watermark {
        params.push(Value::Integer(watermark));
    }
}

const OWNER_SQL: &str = "source_key = ? AND source_id = ? AND session_id IS ? AND access_domain = ? AND grant_binding = ?";

struct OwnerStream {
    owner: EvidenceOwner,
    source_key: i64,
    grant_binding: [u8; 32],
    bound: OwnerBound,
    overlap_loaded: bool,
    old_buffer: VecDeque<DirectoryEntry>,
    old_cursor: Option<(RecordKey, i64)>,
    old_exhausted: bool,
    hot_cursor: Option<RecordKey>,
    hot_exhausted: bool,
    hot_head: Option<Candidate>,
    block_streams: Vec<BlockStream>,
    pending: Option<Candidate>,
}

#[derive(Clone, Debug)]
struct Candidate {
    source_id: String,
    source_key: i64,
    grant_binding: [u8; 32],
    observed_at: i64,
    event_id: String,
    revision: u32,
    history_sequence: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_digest: [u8; 32],
    tombstone: bool,
    payload: CandidatePayload,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
enum CandidatePayload {
    Hot,
    Block(Option<Observation>),
}

impl Candidate {
    fn key(&self) -> RecordKey {
        RecordKey {
            observed_at: self.observed_at,
            event_id: self.event_id.clone(),
            revision: i64::from(self.revision),
        }
    }
}

#[derive(Clone, Debug)]
struct BlockStream {
    block_id: i64,
    records: VecDeque<ParsedRecord>,
    head: Option<ParsedRecord>,
}

#[derive(Clone, Debug)]
struct ParsedRecord {
    observed_at: i64,
    event_id: String,
    revision: u32,
    history_sequence: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_digest: [u8; 32],
    tombstone: bool,
    observation: Option<Observation>,
    record_digest: [u8; 32],
}

impl ParsedRecord {
    fn key(&self) -> RecordKey {
        RecordKey {
            observed_at: self.observed_at,
            event_id: self.event_id.clone(),
            revision: i64::from(self.revision),
        }
    }
}

fn parse_record_bytes(
    source_id: &str,
    session_id: Option<&str>,
    record_bytes: &[u8],
) -> Result<ParsedRecord, D11Error> {
    if record_bytes.len() < 2 || record_bytes.len() > MAX_RECORD_BYTES {
        return Err(D11Error::Corrupt("record length outside bounded frame"));
    }
    let flag = record_bytes[0];
    let envelope = EvidenceEnvelopeV4::decode(&record_bytes[1..])
        .map_err(|_| D11Error::Corrupt("record envelope is invalid"))?;
    if envelope.history_sequence == 0 || envelope.observed_at_unix_ns > i64::MAX as u64 {
        return Err(D11Error::Corrupt("envelope sequence or timestamp invalid"));
    }
    validate_identifier("event_id", &envelope.event_id, MAX_EVENT_ID_BYTES)
        .map_err(|_| D11Error::Corrupt("envelope event_id invalid"))?;
    validate_optional_identifier(
        "worker_id",
        envelope.worker_id.as_deref(),
        MAX_IDENTITY_BYTES,
    )
    .map_err(|_| D11Error::Corrupt("envelope worker_id invalid"))?;
    validate_optional_identifier("turn_id", envelope.turn_id.as_deref(), MAX_IDENTITY_BYTES)
        .map_err(|_| D11Error::Corrupt("envelope turn_id invalid"))?;
    validate_optional_identifier(
        "operation_id",
        envelope.operation_id.as_deref(),
        MAX_IDENTITY_BYTES,
    )
    .map_err(|_| D11Error::Corrupt("envelope operation_id invalid"))?;
    let observed_at = i64::try_from(envelope.observed_at_unix_ns)
        .map_err(|_| D11Error::Corrupt("envelope timestamp overflow"))?;
    let record_digest: [u8; 32] = Sha256::digest(record_bytes).into();
    match flag {
        1 => {
            let kind: ObservationKind = serde_json::from_slice(&envelope.payload)
                .map_err(|_| D11Error::Corrupt("live record kind payload is invalid"))?;
            let observation = Observation {
                harness_id: ExtensionId::parse(source_id.to_owned())
                    .map_err(|_| D11Error::Corrupt("record source is invalid"))?,
                event_id: envelope.event_id.clone(),
                revision: envelope.revision,
                identity: ObservationIdentity {
                    scope: if session_id.is_some() {
                        ObservationScope::Session
                    } else {
                        ObservationScope::Source
                    },
                    session_id: session_id.map(str::to_owned),
                    worker_id: envelope.worker_id.clone(),
                    turn_id: envelope.turn_id.clone(),
                    operation_id: envelope.operation_id.clone(),
                },
                observed_at_unix_ns: envelope.observed_at_unix_ns,
                kind,
            };
            let digest = v2_receipts::event_digest(source_id, &observation)
                .map_err(|_| D11Error::Corrupt("record event digest failed"))?;
            if *digest.as_bytes() != envelope.event_digest {
                return Err(D11Error::Corrupt(
                    "live record digest does not match envelope",
                ));
            }
            Ok(ParsedRecord {
                observed_at,
                event_id: envelope.event_id,
                revision: envelope.revision,
                history_sequence: envelope.history_sequence,
                worker_id: envelope.worker_id,
                turn_id: envelope.turn_id,
                operation_id: envelope.operation_id,
                event_digest: envelope.event_digest,
                tombstone: false,
                observation: Some(observation),
                record_digest,
            })
        }
        2 => {
            if !envelope.payload.is_empty() {
                return Err(D11Error::Corrupt("tombstone record has payload"));
            }
            let digest = tombstone_event_digest(
                source_id,
                &envelope.event_id,
                envelope.revision,
                envelope.history_sequence,
                envelope.observed_at_unix_ns,
                envelope.worker_id.as_deref(),
                envelope.turn_id.as_deref(),
                envelope.operation_id.as_deref(),
            );
            if digest != envelope.event_digest {
                return Err(D11Error::Corrupt(
                    "tombstone digest does not match envelope",
                ));
            }
            Ok(ParsedRecord {
                observed_at,
                event_id: envelope.event_id,
                revision: envelope.revision,
                history_sequence: envelope.history_sequence,
                worker_id: envelope.worker_id,
                turn_id: envelope.turn_id,
                operation_id: envelope.operation_id,
                event_digest: envelope.event_digest,
                tombstone: true,
                observation: None,
                record_digest,
            })
        }
        _ => Err(D11Error::Corrupt("record flag is invalid")),
    }
}

pub(crate) fn write_hot_record(
    connection: &Connection,
    handle: &RangeGrantHandle,
    input: &D11RecordInput,
) -> Result<(), D11Error> {
    let auth = authenticate_range_grant(connection, handle)?;
    let built = build_record(&auth, input)?;
    let observed_at = i64::try_from(input.observed_at_unix_ns)
        .map_err(|_| D11Error::Invalid("observed timestamp overflow"))?;
    let history_sequence = i64::try_from(input.history_sequence)
        .map_err(|_| D11Error::Invalid("history_sequence overflow"))?;
    let revision = i64::from(input.revision);
    let state = if built.tombstone { "tombstone" } else { "live" };
    let transaction = connection.unchecked_transaction()?;
    transaction.execute(
        "INSERT INTO d11_hot_rows
         (source_key, source_id, session_id, access_domain, grant_binding,
          event_id, revision, history_sequence, observed_at_unix_ns,
          event_digest, record_digest, state, worker_id, turn_id, operation_id, envelope)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            auth.source_key,
            auth.source_id,
            auth.session_id,
            auth.access_domain,
            auth.grant_binding.as_slice(),
            built.event_id,
            revision,
            history_sequence,
            observed_at,
            built.event_digest.as_slice(),
            built.record_digest.as_slice(),
            state,
            input.worker_id,
            input.turn_id,
            input.operation_id,
            built.envelope_bytes.as_slice(),
        ],
    )?;
    transaction.execute(
        "INSERT INTO d11_revisions (source_key, event_id, revision, history_sequence)
         VALUES (?1, ?2, ?3, ?4)",
        params![auth.source_key, built.event_id, revision, history_sequence],
    )?;
    transaction.execute(
        "INSERT INTO d11_exact_replay
         (grant_binding, source_key, source_id, session_id, access_domain,
          event_id, revision, event_digest, record_digest, state,
          block_id, record_ordinal)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'hot', NULL, NULL)",
        params![
            auth.grant_binding.as_slice(),
            auth.source_key,
            auth.source_id,
            auth.session_id,
            auth.access_domain,
            built.event_id,
            revision,
            built.event_digest.as_slice(),
            built.record_digest.as_slice(),
        ],
    )?;
    advance_contiguous_coverage(&transaction)?;
    transaction.commit()?;
    Ok(())
}

fn advance_contiguous_coverage(transaction: &Transaction<'_>) -> Result<(), D11Error> {
    // Publish only the contiguous prefix of history sequences present in the
    // indexed revisions table, so an out-of-order block or hot record cannot
    // raise snapshot coverage past missing history.
    let mut statement = transaction
        .prepare("SELECT history_sequence FROM d11_revisions WHERE history_sequence > 0")?;
    let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
    let mut sequences = Vec::new();
    for row in rows {
        sequences.push(row?);
    }
    sequences.sort_unstable();
    sequences.dedup();
    let mut contiguous = 0i64;
    for sequence in sequences {
        if sequence == contiguous + 1 {
            contiguous = sequence;
        } else if sequence > contiguous + 1 {
            break;
        }
    }
    if contiguous > 0 {
        transaction.execute(
            "INSERT INTO d11_meta (singleton, coverage_watermark) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET
                 coverage_watermark = MAX(coverage_watermark, excluded.coverage_watermark)",
            [contiguous],
        )?;
    }
    Ok(())
}

pub(crate) fn write_archive_block(
    connection: &Connection,
    handle: &RangeGrantHandle,
    records: &[D11RecordInput],
    snapshot_coverage_watermark: u64,
    archived_at_unix_ns: u64,
) -> Result<i64, D11Error> {
    if records.is_empty() || records.len() > MAX_BLOCK_RECORDS {
        return Err(D11Error::Invalid(
            "archive block record count out of bounds",
        ));
    }
    if snapshot_coverage_watermark > i64::MAX as u64 || archived_at_unix_ns > i64::MAX as u64 {
        return Err(D11Error::Invalid(
            "snapshot coverage or archive time out of range",
        ));
    }
    let auth = authenticate_range_grant(connection, handle)?;
    let mut built_records = Vec::with_capacity(records.len());
    let mut framed_total = 0usize;
    for input in records {
        if input.history_sequence > snapshot_coverage_watermark {
            return Err(D11Error::Invalid(
                "record history sequence exceeds block snapshot coverage",
            ));
        }
        let built = build_record(&auth, input)?;
        framed_total = framed_total
            .checked_add(built.record_bytes.len() + 4)
            .ok_or(D11Error::Invalid("block uncompressed size overflow"))?;
        if framed_total > MAX_BLOCK_UNCOMPRESSED_BYTES {
            return Err(D11Error::Invalid("block exceeds uncompressed bounds"));
        }
        built_records.push(built);
    }
    let evidence_records = built_records
        .iter()
        .map(|record| {
            EvidenceRecord::new(
                auth.owner.clone(),
                record.observed_at_unix_ns,
                record.record_bytes.clone(),
            )
        })
        .collect::<Vec<_>>();
    let prepared =
        evidence_blocks::prepare_evidence_records(&evidence_records, archived_at_unix_ns)?;
    let transaction = connection.unchecked_transaction()?;
    let archived = evidence_blocks::insert_prepared_evidence_records_in(&transaction, prepared)?;
    if archived.report.stored_blocks != 1
        || archived.report.archived_records != built_records.len()
        || !archived.report.oversized.is_empty()
        || archived.assignments.len() != built_records.len()
        || archived
            .assignments
            .iter()
            .any(|assignment| assignment.input_index >= built_records.len())
    {
        return Err(D11Error::Invalid(
            "records did not encode into exactly one immutable block",
        ));
    }
    let block_id = archived.assignments[0].block_id;
    if block_id <= 0
        || archived
            .assignments
            .iter()
            .any(|assignment| assignment.block_id != block_id)
    {
        return Err(D11Error::Corrupt(
            "encoded block assignments are inconsistent",
        ));
    }
    let mut slots = vec![None; built_records.len()];
    for assignment in &archived.assignments {
        if assignment.slot >= MAX_BLOCK_RECORDS || slots[assignment.input_index].is_some() {
            return Err(D11Error::Corrupt("encoded block slot uniqueness violated"));
        }
        slots[assignment.input_index] = Some(assignment.slot);
    }
    if slots.iter().any(Option::is_none) {
        return Err(D11Error::Corrupt("encoded block lost a record slot"));
    }
    let mut low = record_key_from_built(&built_records[0]);
    let mut high = low.clone();
    let mut min_sequence = built_records[0].history_sequence;
    let mut max_sequence = built_records[0].history_sequence;
    for record in &built_records {
        let key = record_key_from_built(record);
        if key.cmp_owner(&low) == Ordering::Less {
            low = key.clone();
        }
        if key.cmp_owner(&high) == Ordering::Greater {
            high = key;
        }
        min_sequence = min_sequence.min(record.history_sequence);
        max_sequence = max_sequence.max(record.history_sequence);
    }
    transaction.execute(
        "INSERT INTO d11_directory
         (block_id, source_key, source_id, session_id, access_domain, grant_binding,
          low_observed_at_unix_ns, low_event_id, low_revision,
          high_observed_at_unix_ns, high_event_id, high_revision,
          min_history_sequence, max_history_sequence, snapshot_coverage_watermark)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            block_id,
            auth.source_key,
            auth.source_id,
            auth.session_id,
            auth.access_domain,
            auth.grant_binding.as_slice(),
            low.observed_at,
            low.event_id,
            low.revision,
            high.observed_at,
            high.event_id,
            high.revision,
            min_sequence as i64,
            max_sequence as i64,
            snapshot_coverage_watermark as i64,
        ],
    )?;
    for (index, record) in built_records.iter().enumerate() {
        let slot = slots[index].expect("validated slot");
        transaction.execute(
            "INSERT INTO d11_revisions (source_key, event_id, revision, history_sequence)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                auth.source_key,
                record.event_id,
                i64::from(record.revision),
                record.history_sequence as i64,
            ],
        )?;
        transaction.execute(
            "INSERT INTO d11_exact_replay
             (grant_binding, source_key, source_id, session_id, access_domain,
              event_id, revision, event_digest, record_digest, state,
              block_id, record_ordinal)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'archive', ?10, ?11)",
            params![
                auth.grant_binding.as_slice(),
                auth.source_key,
                auth.source_id,
                auth.session_id,
                auth.access_domain,
                record.event_id,
                i64::from(record.revision),
                record.event_digest.as_slice(),
                record.record_digest.as_slice(),
                block_id,
                i64::try_from(slot).expect("small slot"),
            ],
        )?;
    }
    advance_contiguous_coverage(&transaction)?;
    transaction.commit()?;
    Ok(block_id)
}

fn record_key_from_built(record: &BuiltRecord) -> RecordKey {
    RecordKey {
        observed_at: i64::try_from(record.observed_at_unix_ns)
            .expect("validated timestamp fits SQLite"),
        event_id: record.event_id.clone(),
        revision: i64::from(record.revision),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum ExactReplayRecord {
    Live(Observation),
    Tombstone,
    Retired,
}

/// Exact replay lookup resolves one owner-keyed row and, for archive rows,
/// reads at most one bounded evidence block through the V5 statement-VM budget.
/// It never scans historical directory pages.
pub(crate) fn exact_replay_lookup(
    transaction: &Transaction<'_>,
    handle: &RangeGrantHandle,
    event_id: &str,
    revision: u32,
) -> Result<Option<ExactReplayRecord>, D11Error> {
    exact_replay_lookup_with_vm_limit(
        transaction,
        handle,
        event_id,
        revision,
        PINNED_SPARSE_VM_STEPS,
    )
}

fn exact_replay_lookup_with_vm_limit(
    transaction: &Transaction<'_>,
    handle: &RangeGrantHandle,
    event_id: &str,
    revision: u32,
    max_vm_steps: u64,
) -> Result<Option<ExactReplayRecord>, D11Error> {
    let connection: &Connection = transaction;
    let vm_scope = StatementVmScope::start(connection)
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let budget = StatementVmBudget::new(&vm_scope, max_vm_steps);
    let auth = authenticate_range_grant(transaction, handle)?;
    check_vm(budget)?;
    validate_identifier("event_id", event_id, MAX_EVENT_ID_BYTES)?;
    type ExactRow = (Vec<u8>, Option<Vec<u8>>, String, Option<i64>, Option<i64>);
    let row: Option<ExactRow> = transaction
        .query_row(
            "SELECT event_digest, record_digest, state, block_id, record_ordinal
             FROM d11_exact_replay
             WHERE grant_binding = ?1 AND source_key = ?2
               AND session_id IS ?3 AND access_domain = ?4
               AND event_id = ?5 AND revision = ?6",
            params![
                auth.grant_binding.as_slice(),
                auth.source_key,
                auth.session_id,
                auth.access_domain,
                event_id,
                i64::from(revision),
            ],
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
    check_vm(budget)?;
    let Some((event_digest, record_digest, state, block_id, ordinal)) = row else {
        return Ok(None);
    };
    let event_digest: [u8; 32] = event_digest
        .try_into()
        .map_err(|_| D11Error::Corrupt("exact replay event digest length invalid"))?;
    match state.as_str() {
        "retired" => {
            if block_id.is_some() || ordinal.is_some() || record_digest.is_some() {
                return Err(D11Error::Corrupt(
                    "retired exact replay row has block reference",
                ));
            }
            Ok(Some(ExactReplayRecord::Retired))
        }
        "hot" => {
            let record_digest: [u8; 32] = record_digest
                .ok_or(D11Error::Corrupt(
                    "hot exact replay row missing record digest",
                ))?
                .try_into()
                .map_err(|_| D11Error::Corrupt("hot record digest length invalid"))?;
            if block_id.is_some() || ordinal.is_some() {
                return Err(D11Error::Corrupt(
                    "hot exact replay row has block reference",
                ));
            }
            let parsed = read_hot_exact(
                transaction,
                &auth,
                event_id,
                revision,
                event_digest,
                record_digest,
            )?;
            check_vm(budget)?;
            Ok(Some(if parsed.tombstone {
                ExactReplayRecord::Tombstone
            } else {
                ExactReplayRecord::Live(
                    parsed
                        .observation
                        .ok_or(D11Error::Corrupt("live hot record has no observation"))?,
                )
            }))
        }
        "archive" => {
            let block_id = block_id
                .filter(|id| *id > 0)
                .ok_or(D11Error::Corrupt("archive exact replay row missing block"))?;
            let ordinal = ordinal
                .filter(|slot| (0..MAX_BLOCK_RECORDS as i64).contains(slot))
                .ok_or(D11Error::Corrupt("archive exact replay row missing slot"))?;
            let record_digest: [u8; 32] = record_digest
                .ok_or(D11Error::Corrupt(
                    "archive exact replay row missing record digest",
                ))?
                .try_into()
                .map_err(|_| D11Error::Corrupt("archive record digest length invalid"))?;
            type DirectoryOwnerRow = (i64, String, Option<String>, String, Vec<u8>);
            let directory_row: Option<DirectoryOwnerRow> = transaction
                .query_row(
                    "SELECT source_key, source_id, session_id, access_domain, grant_binding
                     FROM d11_directory WHERE block_id = ?1",
                    [block_id],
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
            let Some((source_key, source_id, session_id, access_domain, binding)) = directory_row
            else {
                return Err(D11Error::Corrupt(
                    "exact replay block is absent from sparse directory",
                ));
            };
            if source_key != auth.source_key
                || source_id != auth.source_id
                || session_id != auth.session_id
                || access_domain != auth.access_domain
                || binding.as_slice() != auth.grant_binding
            {
                return Err(D11Error::Corrupt(
                    "exact replay block escaped authenticated exact owner",
                ));
            }
            let block = evidence_blocks::read_evidence_block_by_id_v5_in(
                transaction,
                &auth.owner,
                block_id,
                budget,
            )?;
            check_vm(budget)?;
            let slot = usize::try_from(ordinal).map_err(|_| D11Error::Corrupt("slot invalid"))?;
            let record_bytes = block
                .records
                .get(slot)
                .ok_or(D11Error::Corrupt("exact replay slot outside decoded block"))?;
            let parsed = parse_record_bytes(
                auth.owner.source_id(),
                auth.owner.session_id(),
                record_bytes,
            )?;
            if parsed.event_id != event_id
                || parsed.revision != revision
                || parsed.event_digest != event_digest
                || parsed.record_digest != record_digest
            {
                return Err(D11Error::Corrupt(
                    "archived exact replay record does not match keyed digest",
                ));
            }
            Ok(Some(if parsed.tombstone {
                ExactReplayRecord::Tombstone
            } else {
                ExactReplayRecord::Live(
                    parsed
                        .observation
                        .ok_or(D11Error::Corrupt("live archive record has no observation"))?,
                )
            }))
        }
        _ => Err(D11Error::Corrupt("exact replay state is invalid")),
    }
}

fn read_hot_exact(
    transaction: &Transaction<'_>,
    auth: &RangeGrantAuth,
    event_id: &str,
    revision: u32,
    event_digest: [u8; 32],
    record_digest: [u8; 32],
) -> Result<ParsedRecord, D11Error> {
    type HotRow = (
        i64,
        String,
        Option<String>,
        String,
        Vec<u8>,
        String,
        i64,
        i64,
        Vec<u8>,
        Vec<u8>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<u8>,
    );
    let row: Option<HotRow> = transaction
        .query_row(
            "SELECT source_key, source_id, session_id, access_domain, grant_binding,
                    event_id, revision, observed_at_unix_ns, event_digest, record_digest,
                    state, worker_id, turn_id, operation_id, envelope
             FROM d11_hot_rows
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![auth.source_key, event_id, i64::from(revision)],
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
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                ))
            },
        )
        .optional()?;
    let Some((
        source_key,
        source_id,
        session_id,
        access_domain,
        binding,
        stored_event,
        stored_revision,
        observed_at,
        stored_event_digest,
        stored_record_digest,
        state,
        worker_id,
        turn_id,
        operation_id,
        envelope,
    )) = row
    else {
        return Err(D11Error::Corrupt(
            "hot exact replay row missing from hot table",
        ));
    };
    if source_key != auth.source_key
        || source_id != auth.source_id
        || session_id != auth.session_id
        || access_domain != auth.access_domain
        || binding.as_slice() != auth.grant_binding
        || stored_event != event_id
        || stored_revision != i64::from(revision)
        || observed_at < 0
        || stored_event_digest.as_slice() != event_digest
        || stored_record_digest.as_slice() != record_digest
    {
        return Err(D11Error::Corrupt("hot row metadata mismatch"));
    }
    let flag = match state.as_str() {
        "live" => 1u8,
        "tombstone" => 2u8,
        _ => return Err(D11Error::Corrupt("hot row state invalid")),
    };
    let mut record_bytes = Vec::with_capacity(1 + envelope.len());
    record_bytes.push(flag);
    record_bytes.extend_from_slice(&envelope);
    let parsed = parse_record_bytes(
        auth.owner.source_id(),
        auth.owner.session_id(),
        &record_bytes,
    )?;
    if parsed.event_id != event_id
        || parsed.revision != revision
        || parsed.event_digest != event_digest
        || parsed.record_digest != record_digest
    {
        return Err(D11Error::Corrupt("hot row digest or key mismatch"));
    }
    if parsed.worker_id != worker_id
        || parsed.turn_id != turn_id
        || parsed.operation_id != operation_id
    {
        return Err(D11Error::Corrupt(
            "hot row identity columns mismatch envelope",
        ));
    }
    Ok(parsed)
}

#[derive(Clone, Debug)]
pub(crate) struct RangeSnapshot {
    pub(crate) snapshot_id: ReadSnapshot,
    pub(crate) history_watermark: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct RangeReadBudgets {
    pub(crate) max_candidate_keys: usize,
    pub(crate) max_directory_page: usize,
    pub(crate) max_directory_entries: usize,
    pub(crate) max_overlap_blocks: usize,
    pub(crate) max_decoded_records: usize,
    pub(crate) max_decoded_bytes: usize,
    pub(crate) max_block_reads: usize,
    pub(crate) max_latest_revision_rows: usize,
    pub(crate) max_locator_work_units: usize,
    pub(crate) max_vm_steps: u64,
    pub(crate) max_pager_page_acquisitions: u64,
}

impl RangeReadBudgets {
    pub(crate) fn sparse() -> Self {
        Self {
            max_candidate_keys: 4_096,
            max_directory_page: 8,
            max_directory_entries: 1_024,
            max_overlap_blocks: 16,
            max_decoded_records: 512,
            max_decoded_bytes: 4 * 1024 * 1024,
            max_block_reads: 32,
            max_latest_revision_rows: 16,
            max_locator_work_units: PINNED_SPARSE_LOCATOR_LIMIT,
            max_vm_steps: PINNED_SPARSE_VM_STEPS,
            max_pager_page_acquisitions: PINNED_SPARSE_PAGER_LIMIT,
        }
    }

    pub(crate) fn continuous() -> Self {
        Self {
            max_candidate_keys: 4_096,
            max_directory_page: 8,
            max_directory_entries: 512,
            max_overlap_blocks: 16,
            max_decoded_records: 512,
            max_decoded_bytes: 4 * 1024 * 1024,
            max_block_reads: 16,
            max_latest_revision_rows: 16,
            max_locator_work_units: PINNED_CONTINUOUS_LOCATOR_LIMIT,
            max_vm_steps: PINNED_CONTINUOUS_VM_STEPS,
            max_pager_page_acquisitions: PINNED_CONTINUOUS_PAGER_LIMIT,
        }
    }
}

impl Default for RangeReadBudgets {
    fn default() -> Self {
        Self::sparse()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RangeHistoryQuery<'a> {
    pub(crate) limit: usize,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) source_id: Option<&'a str>,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) turn_id: Option<&'a str>,
    pub(crate) worker_filter: Option<Option<&'a str>>,
    pub(crate) before: Option<&'a ObservationPosition>,
    pub(crate) authorized_owners: &'a [EvidenceOwner],
    pub(crate) latest_revision_only: bool,
    pub(crate) budgets: RangeReadBudgets,
}

#[derive(Clone, Debug)]
pub(crate) enum RangeCoverage {
    Complete,
    Incomplete {
        snapshot_id: ReadSnapshot,
        before: Option<ObservationPosition>,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RangeWork {
    pub(crate) candidate_keys: usize,
    pub(crate) directory_probes: usize,
    pub(crate) directory_entries: usize,
    pub(crate) overlap_probes: usize,
    pub(crate) overlap_entries: usize,
    pub(crate) hot_probes: usize,
    pub(crate) hot_rows: usize,
    pub(crate) block_metadata_probes: usize,
    pub(crate) block_head_entries: usize,
    pub(crate) latest_revision_probes: usize,
    pub(crate) latest_revision_rows: usize,
    pub(crate) revalidation_probes: usize,
    pub(crate) locator_work_units: usize,
    pub(crate) sqlite_vm_steps: u64,
    pub(crate) completed_sql_statements: u64,
    pub(crate) progress_callbacks: u64,
    pub(crate) pager_page_acquisitions: u64,
    pub(crate) pager_cache_misses: u64,
    pub(crate) pager_page_acquisition_overshoot: u64,
    pub(crate) decoded_records: usize,
    pub(crate) decoded_bytes: usize,
    pub(crate) block_reads: usize,
    pub(crate) max_decoded_block_frame_bytes: usize,
    pub(crate) max_decoded_block_uncompressed_bytes: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct RangeHistoryResult {
    pub(crate) page: ObservationPage,
    pub(crate) coverage: RangeCoverage,
    pub(crate) work: RangeWork,
}

#[derive(Clone, Copy)]
enum LocatorKind {
    DirectoryProbe,
    DirectoryEntry,
    OverlapProbe,
    OverlapEntry,
    HotProbe,
    HotRow,
    BlockMetadataProbe,
    BlockHeadEntry,
    LatestRevisionProbe,
    LatestRevisionRow,
    RevalidationProbe,
}

fn charge_locator(work: &mut RangeWork, maximum: usize, kind: LocatorKind) -> bool {
    if work.locator_work_units >= maximum {
        return false;
    }
    work.locator_work_units += 1;
    match kind {
        LocatorKind::DirectoryProbe => work.directory_probes += 1,
        LocatorKind::DirectoryEntry => work.directory_entries += 1,
        LocatorKind::OverlapProbe => work.overlap_probes += 1,
        LocatorKind::OverlapEntry => work.overlap_entries += 1,
        LocatorKind::HotProbe => work.hot_probes += 1,
        LocatorKind::HotRow => work.hot_rows += 1,
        LocatorKind::BlockMetadataProbe => work.block_metadata_probes += 1,
        LocatorKind::BlockHeadEntry => work.block_head_entries += 1,
        LocatorKind::LatestRevisionProbe => work.latest_revision_probes += 1,
        LocatorKind::LatestRevisionRow => work.latest_revision_rows += 1,
        LocatorKind::RevalidationProbe => work.revalidation_probes += 1,
    }
    true
}

fn check_vm(budget: StatementVmBudget<'_, '_>) -> Result<(), D11Error> {
    if budget.exceeded() {
        Err(D11Error::BudgetIncomplete)
    } else {
        Ok(())
    }
}

fn validate_query(query: &RangeHistoryQuery<'_>, snapshot: &RangeSnapshot) -> Result<(), D11Error> {
    if query.limit == 0 || query.limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(D11Error::Invalid("query limit is outside durable bounds"));
    }
    if snapshot.history_watermark < 0 {
        return Err(D11Error::Invalid("snapshot history watermark is negative"));
    }
    if let Some(requested) = &query.snapshot_id
        && *requested != snapshot.snapshot_id
    {
        return Err(D11Error::Invalid(
            "requested snapshot does not match query snapshot",
        ));
    }
    if query.authorized_owners.len() > MAX_AUTHORIZED_OWNERS {
        return Err(D11Error::Invalid(
            "authorized owner count exceeds its bound",
        ));
    }
    if query.budgets.max_candidate_keys == 0
        || query.budgets.max_directory_page == 0
        || query.budgets.max_directory_entries == 0
        || query.budgets.max_overlap_blocks == 0
        || query.budgets.max_decoded_records == 0
        || query.budgets.max_decoded_bytes == 0
        || query.budgets.max_block_reads == 0
        || query.budgets.max_latest_revision_rows == 0
        || query.budgets.max_locator_work_units == 0
        || query.budgets.max_vm_steps == 0
        || query.budgets.max_pager_page_acquisitions == 0
    {
        return Err(D11Error::Invalid("D11 read budget is zero or absent"));
    }
    if let Some(source_id) = query.source_id {
        validate_source_id(source_id)?;
    }
    if let Some(session_id) = query.session_id {
        validate_optional_identifier("session_id", Some(session_id), MAX_SESSION_ID_BYTES)?;
        if session_id.is_empty() {
            return Err(D11Error::Invalid("session_id filter is empty"));
        }
    }
    if let Some(turn_id) = query.turn_id {
        validate_optional_identifier("turn_id", Some(turn_id), MAX_IDENTITY_BYTES)?;
        if turn_id.is_empty() {
            return Err(D11Error::Invalid("turn_id filter is empty"));
        }
    }
    if let Some(Some(worker)) = query.worker_filter {
        validate_optional_identifier("worker_id", Some(worker), MAX_IDENTITY_BYTES)?;
        if worker.is_empty() {
            return Err(D11Error::Invalid("worker filter is empty"));
        }
    }
    for owner in query.authorized_owners {
        validate_source_id(owner.source_id())?;
        if let Some(session) = owner.session_id()
            && (session.is_empty()
                || session.len() > MAX_SESSION_ID_BYTES
                || session.contains('\0'))
        {
            return Err(D11Error::Invalid("authorized owner session is invalid"));
        }
        if owner.access_domain().is_empty()
            || owner.access_domain().len() > MAX_ACCESS_DOMAIN_BYTES
            || owner.access_domain().contains('\0')
        {
            return Err(D11Error::Invalid(
                "authorized owner access domain is invalid",
            ));
        }
    }
    if let Some(before) = query.before {
        if before.observed_at_unix_ns > i64::MAX as u64 {
            return Err(D11Error::Invalid("cursor timestamp exceeds SQLite range"));
        }
        validate_source_id(&before.harness_id)
            .map_err(|_| D11Error::Invalid("cursor source is invalid"))?;
        validate_identifier("event_id", &before.event_id, MAX_EVENT_ID_BYTES)
            .map_err(|_| D11Error::Invalid("cursor event_id is invalid"))?;
        if before.snapshot_id != snapshot.snapshot_id {
            return Err(D11Error::Invalid(
                "cursor does not match the query scope or snapshot",
            ));
        }
        if let Some(source_id) = query.source_id
            && before.harness_id != source_id
        {
            return Err(D11Error::Invalid(
                "cursor does not match the query scope or snapshot",
            ));
        }
        if !query
            .authorized_owners
            .iter()
            .any(|owner| owner.source_id() == before.harness_id)
        {
            return Err(D11Error::Invalid(
                "cursor source is outside the authorized owner scope",
            ));
        }
    }
    Ok(())
}

fn empty_result(snapshot_id: ReadSnapshot) -> RangeHistoryResult {
    RangeHistoryResult {
        page: ObservationPage {
            observations: Vec::new(),
            has_more: false,
            snapshot_id,
        },
        coverage: RangeCoverage::Complete,
        work: RangeWork::default(),
    }
}

fn position_for_candidate(candidate: &Candidate, snapshot_id: ReadSnapshot) -> ObservationPosition {
    ObservationPosition {
        observed_at_unix_ns: u64::try_from(candidate.observed_at)
            .expect("validated candidate timestamp is nonnegative"),
        harness_id: candidate.source_id.clone(),
        event_id: candidate.event_id.clone(),
        revision: candidate.revision,
        snapshot_id,
    }
}

struct RangeEngine<'a, 't> {
    transaction: &'a Transaction<'t>,
    snapshot: RangeSnapshot,
    budgets: RangeReadBudgets,
    max_locator_work_units: usize,
    work: RangeWork,
    latest_cache: BTreeMap<(i64, String), u32>,
    observations: Vec<Observation>,
    last_processed: Option<ObservationPosition>,
    budget_incomplete: bool,
}

impl<'a, 't> RangeEngine<'a, 't> {
    fn new(
        transaction: &'a Transaction<'t>,
        snapshot: RangeSnapshot,
        budgets: RangeReadBudgets,
    ) -> Self {
        let max_locator_work_units = budgets.max_locator_work_units;
        Self {
            transaction,
            snapshot,
            budgets,
            max_locator_work_units,
            work: RangeWork::default(),
            latest_cache: BTreeMap::new(),
            observations: Vec::new(),
            last_processed: None,
            budget_incomplete: false,
        }
    }

    fn run<F>(
        &mut self,
        query: &RangeHistoryQuery<'_>,
        budget: StatementVmBudget<'_, '_>,
        pager_scope: &PagerPageScope<'_>,
        project: &mut F,
    ) -> Result<(), D11Error>
    where
        F: FnMut(&Observation) -> bool,
    {
        let coverage: Option<i64> = self
            .transaction
            .query_row(
                "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        check_vm(budget)?;
        let coverage =
            coverage.ok_or(D11Error::Corrupt("directory coverage metadata is missing"))?;
        if coverage < 0 {
            return Err(D11Error::Corrupt(
                "directory coverage watermark is negative",
            ));
        }
        if self.snapshot.history_watermark > coverage {
            return Err(D11Error::SnapshotNotCovered(
                "pinned snapshot watermark exceeds indexed directory coverage",
            ));
        }

        let mut owners = BTreeSet::new();
        for owner in query.authorized_owners {
            if let Some(source_id) = query.source_id
                && owner.source_id() != source_id
            {
                continue;
            }
            if let Some(session_id) = query.session_id
                && owner.session_id() != Some(session_id)
            {
                continue;
            }
            owners.insert(owner.clone());
        }
        if owners.is_empty() {
            return Ok(());
        }

        let mut streams = Vec::with_capacity(owners.len());
        for owner in owners {
            if !charge_locator(
                &mut self.work,
                self.max_locator_work_units,
                LocatorKind::RevalidationProbe,
            ) {
                return Err(D11Error::BudgetIncomplete);
            }
            enum GrantResolution {
                Missing,
                Ambiguous,
                Found(i64, [u8; 32]),
            }
            let resolution = {
                let mut statement = self.transaction.prepare(
                    "SELECT source_key, grant_binding FROM d11_grants
                     WHERE source_id = ?1 AND session_id IS ?2
                       AND access_domain = ?3 AND enabled = 1
                     LIMIT 2",
                )?;
                let rows = statement.query_map(
                    params![owner.source_id(), owner.session_id(), owner.access_domain()],
                    |row| {
                        let source_key: i64 = row.get(0)?;
                        let binding: Vec<u8> = row.get(1)?;
                        Ok((source_key, binding))
                    },
                )?;
                let mut found = Vec::new();
                for row in rows {
                    found.push(row?);
                }
                match found.len() {
                    0 => GrantResolution::Missing,
                    1 => {
                        let (source_key, binding) = found.remove(0);
                        if source_key <= 0 {
                            return Err(D11Error::Corrupt("grant source key is not positive"));
                        }
                        let binding: [u8; 32] = binding
                            .try_into()
                            .map_err(|_| D11Error::Corrupt("grant binding length invalid"))?;
                        GrantResolution::Found(source_key, binding)
                    }
                    _ => GrantResolution::Ambiguous,
                }
            };
            check_vm(budget)?;
            let (source_key, grant_binding) = match resolution {
                GrantResolution::Found(source_key, binding) => (source_key, binding),
                GrantResolution::Missing => {
                    return Err(D11Error::Denied(
                        "authorized owner has no active persisted grant",
                    ));
                }
                GrantResolution::Ambiguous => {
                    return Err(D11Error::Denied(
                        "authorized owner has ambiguous active grants",
                    ));
                }
            };
            let bound = OwnerBound::from_before(owner.source_id(), query.before);
            streams.push(OwnerStream {
                owner,
                source_key,
                grant_binding,
                bound,
                overlap_loaded: false,
                old_buffer: VecDeque::new(),
                old_cursor: None,
                old_exhausted: false,
                hot_cursor: None,
                hot_exhausted: false,
                hot_head: None,
                block_streams: Vec::new(),
                pending: None,
            });
        }

        loop {
            if self.observations.len() > query.limit {
                break;
            }
            for stream in &mut streams {
                prepare_owner(self, stream, budget)?;
            }
            let mut best_index = None;
            let mut best_key: Option<(i64, Vec<u8>, Vec<u8>, u32)> = None;
            for (index, stream) in streams.iter().enumerate() {
                let Some(candidate) = stream.pending.as_ref() else {
                    continue;
                };
                let key = (
                    candidate.observed_at,
                    candidate.source_id.as_bytes().to_vec(),
                    candidate.event_id.as_bytes().to_vec(),
                    candidate.revision,
                );
                match &best_key {
                    None => {
                        best_key = Some(key);
                        best_index = Some(index);
                    }
                    Some(existing) => match key.cmp(existing) {
                        Ordering::Greater => {
                            best_key = Some(key);
                            best_index = Some(index);
                        }
                        Ordering::Equal => {
                            return Err(D11Error::Corrupt(
                                "duplicate global candidate key across streams",
                            ));
                        }
                        Ordering::Less => {}
                    },
                }
            }
            let Some(index) = best_index else {
                break;
            };
            if self.work.candidate_keys >= self.budgets.max_candidate_keys {
                return Err(D11Error::BudgetIncomplete);
            }
            let owner = streams[index].owner.clone();
            let candidate = take_pending(self, &mut streams[index])?;
            self.work.candidate_keys += 1;
            if candidate.history_sequence > self.snapshot.history_watermark as u64 {
                return Err(D11Error::Corrupt(
                    "visible candidate exceeds pinned snapshot watermark",
                ));
            }
            let worker_matches = match query.worker_filter {
                None => true,
                Some(None) => candidate.worker_id.is_none(),
                Some(Some(worker)) => candidate.worker_id.as_deref() == Some(worker),
            };
            let turn_matches = match query.turn_id {
                None => true,
                Some(turn) => candidate.turn_id.as_deref() == Some(turn),
            };
            if !worker_matches || !turn_matches {
                self.last_processed = Some(position_for_candidate(
                    &candidate,
                    self.snapshot.snapshot_id,
                ));
                if pager_limit_reached(pager_scope, self.budgets.max_pager_page_acquisitions) {
                    return Err(D11Error::BudgetIncomplete);
                }
                continue;
            }
            revalidate_candidate(self, &owner, &candidate, budget)?;
            if query.latest_revision_only {
                let latest = latest_visible_revision(self, &candidate, &budget)?;
                if latest != Some(candidate.revision) {
                    self.last_processed = Some(position_for_candidate(
                        &candidate,
                        self.snapshot.snapshot_id,
                    ));
                    if pager_limit_reached(pager_scope, self.budgets.max_pager_page_acquisitions) {
                        return Err(D11Error::BudgetIncomplete);
                    }
                    continue;
                }
            }
            if candidate.tombstone {
                self.last_processed = Some(position_for_candidate(
                    &candidate,
                    self.snapshot.snapshot_id,
                ));
                if pager_limit_reached(pager_scope, self.budgets.max_pager_page_acquisitions) {
                    return Err(D11Error::BudgetIncomplete);
                }
                continue;
            }
            let observation = match &candidate.payload {
                CandidatePayload::Block(Some(observation)) => observation.clone(),
                CandidatePayload::Block(None) => {
                    return Err(D11Error::Corrupt("live block record has no observation"));
                }
                CandidatePayload::Hot => hydrate_hot(self, &owner, &candidate, budget)?,
            };
            self.last_processed = Some(position_for_candidate(
                &candidate,
                self.snapshot.snapshot_id,
            ));
            if project(&observation) {
                self.observations.push(observation);
            }
            if pager_limit_reached(pager_scope, self.budgets.max_pager_page_acquisitions) {
                return Err(D11Error::BudgetIncomplete);
            }
        }
        Ok(())
    }
}

fn pager_limit_reached(pager_scope: &PagerPageScope<'_>, maximum: u64) -> bool {
    pager_scope
        .snapshot()
        .map(|pager| pager.page_acquisitions() >= maximum)
        .unwrap_or(true)
}

fn revalidate_candidate(
    engine: &mut RangeEngine<'_, '_>,
    owner: &EvidenceOwner,
    candidate: &Candidate,
    budget: StatementVmBudget<'_, '_>,
) -> Result<(), D11Error> {
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::RevalidationProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let exists: Option<i64> = engine
        .transaction
        .query_row(
            "SELECT 1 FROM d11_grants
             WHERE grant_binding = ?1 AND source_key = ?2 AND source_id = ?3
               AND session_id IS ?4 AND access_domain = ?5 AND enabled = 1",
            params![
                candidate.grant_binding.as_slice(),
                candidate.source_key,
                owner.source_id(),
                owner.session_id(),
                owner.access_domain()
            ],
            |row| row.get(0),
        )
        .optional()?;
    check_vm(budget)?;
    if exists.is_none() {
        return Err(D11Error::Denied(
            "authorized owner grant was revoked or rebound during read",
        ));
    }
    Ok(())
}

fn latest_visible_revision(
    engine: &mut RangeEngine<'_, '_>,
    candidate: &Candidate,
    budget: &StatementVmBudget<'_, '_>,
) -> Result<Option<u32>, D11Error> {
    let cache_key = (candidate.source_key, candidate.event_id.clone());
    if let Some(revision) = engine.latest_cache.get(&cache_key) {
        return Ok(Some(*revision));
    }
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::LatestRevisionProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let max_rows = engine.budgets.max_latest_revision_rows;
    let limit = max_rows
        .checked_add(1)
        .ok_or(D11Error::Invalid("latest revision budget overflow"))?;
    let rows: Vec<(i64, i64)> = {
        let mut statement = engine.transaction.prepare(
            "SELECT revision, history_sequence FROM d11_revisions
             WHERE source_key = ?1 AND event_id = ?2
             ORDER BY revision DESC
             LIMIT ?3",
        )?;
        let mapped = statement.query_map(
            params![
                candidate.source_key,
                candidate.event_id,
                i64::try_from(limit).map_err(|_| D11Error::Invalid("latest limit overflow"))?
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        rows
    };
    check_vm(*budget)?;
    let watermark = engine.snapshot.history_watermark as u64;
    for (index, (revision, sequence)) in rows.iter().enumerate() {
        if !charge_locator(
            &mut engine.work,
            engine.max_locator_work_units,
            LocatorKind::LatestRevisionRow,
        ) {
            return Err(D11Error::BudgetIncomplete);
        }
        if *sequence <= 0 || *revision < 0 || *revision > u32::MAX as i64 {
            return Err(D11Error::Corrupt("revision index row is invalid"));
        }
        if index >= max_rows {
            return Err(D11Error::BudgetIncomplete);
        }
        if *sequence as u64 <= watermark {
            let revision = *revision as u32;
            engine.latest_cache.insert(cache_key, revision);
            return Ok(Some(revision));
        }
    }
    if rows.len() > max_rows {
        return Err(D11Error::BudgetIncomplete);
    }
    Err(D11Error::Corrupt(
        "visible candidate revision is missing from revision index",
    ))
}

fn hydrate_hot(
    engine: &mut RangeEngine<'_, '_>,
    owner: &EvidenceOwner,
    candidate: &Candidate,
    budget: StatementVmBudget<'_, '_>,
) -> Result<Observation, D11Error> {
    let remaining = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    if remaining < 2 {
        return Err(D11Error::BudgetIncomplete);
    }
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::HotProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    type HotRow = (
        i64,
        String,
        Option<String>,
        String,
        Vec<u8>,
        String,
        i64,
        i64,
        i64,
        Vec<u8>,
        Vec<u8>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<u8>,
    );
    let row: Option<HotRow> = engine
        .transaction
        .query_row(
            "SELECT source_key, source_id, session_id, access_domain, grant_binding,
                    event_id, revision, history_sequence, observed_at_unix_ns,
                    event_digest, record_digest, state, worker_id, turn_id, operation_id, envelope
             FROM d11_hot_rows
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![
                candidate.source_key,
                candidate.event_id,
                i64::from(candidate.revision)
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
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                ))
            },
        )
        .optional()?;
    check_vm(budget)?;
    let Some((
        source_key,
        source_id,
        session_id,
        access_domain,
        binding,
        event_id,
        revision,
        history_sequence,
        observed_at,
        event_digest,
        record_digest,
        state,
        worker_id,
        turn_id,
        operation_id,
        envelope,
    )) = row
    else {
        return Err(D11Error::Corrupt("selected hot candidate disappeared"));
    };
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::HotRow,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    if source_key != candidate.source_key
        || source_id != owner.source_id()
        || session_id.as_deref() != owner.session_id()
        || access_domain != owner.access_domain()
        || binding.as_slice() != candidate.grant_binding
        || event_id != candidate.event_id
        || revision != i64::from(candidate.revision)
        || history_sequence != candidate.history_sequence as i64
        || observed_at != candidate.observed_at
        || event_digest.as_slice() != candidate.event_digest
        || worker_id != candidate.worker_id
        || turn_id != candidate.turn_id
        || operation_id != candidate.operation_id
    {
        return Err(D11Error::Corrupt(
            "hot candidate metadata changed during hydration",
        ));
    }
    let flag = match state.as_str() {
        "live" if !candidate.tombstone => 1u8,
        "tombstone" if candidate.tombstone => 2u8,
        _ => return Err(D11Error::Corrupt("hot candidate state mismatch")),
    };
    let mut record_bytes = Vec::with_capacity(1 + envelope.len());
    record_bytes.push(flag);
    record_bytes.extend_from_slice(&envelope);
    let parsed = parse_record_bytes(owner.source_id(), owner.session_id(), &record_bytes)?;
    if parsed.event_id != candidate.event_id
        || parsed.revision != candidate.revision
        || parsed.event_digest != candidate.event_digest
        || parsed.record_digest.as_slice() != record_digest
        || parsed.history_sequence != candidate.history_sequence
        || parsed.worker_id != candidate.worker_id
        || parsed.turn_id != candidate.turn_id
        || parsed.operation_id != candidate.operation_id
    {
        return Err(D11Error::Corrupt(
            "hydrated hot row does not match candidate",
        ));
    }
    parsed
        .observation
        .ok_or(D11Error::Corrupt("live hot candidate has no observation"))
}

fn prepare_owner(
    engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
    budget: StatementVmBudget<'_, '_>,
) -> Result<(), D11Error> {
    if stream.pending.is_some() {
        return Ok(());
    }
    if !stream.overlap_loaded {
        load_overlap_blocks(engine, stream, budget)?;
    }
    loop {
        refresh_hot_head(engine, stream, budget)?;
        let mut index = 0;
        while index < stream.block_streams.len() {
            let exhausted = peek_block_head(engine, stream, index)?;
            if exhausted {
                stream.block_streams.remove(index);
            } else {
                index += 1;
            }
        }
        let hot_key = stream.hot_head.as_ref().map(Candidate::key);
        let mut best_key = hot_key.clone();
        let mut duplicate = false;
        for block in &stream.block_streams {
            let Some(head) = &block.head else {
                continue;
            };
            let key = head.key();
            match &best_key {
                None => best_key = Some(key),
                Some(existing) => match key.cmp_owner(existing) {
                    Ordering::Greater => best_key = Some(key),
                    Ordering::Equal => duplicate = true,
                    Ordering::Less => {}
                },
            }
        }
        if duplicate {
            return Err(D11Error::Corrupt(
                "duplicate candidate key across hot and block heads",
            ));
        }
        let next_old_key = ensure_old_buffer(engine, stream, budget)?;
        let need_load = match (&next_old_key, &best_key) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(next), Some(best)) => next.cmp_owner(best) != Ordering::Less,
        };
        if need_load {
            let entry = stream
                .old_buffer
                .pop_front()
                .ok_or(D11Error::Corrupt("directory page buffer disappeared"))?;
            let block = read_directory_block(engine, stream, &entry, budget)?;
            stream.block_streams.push(block);
            continue;
        }
        let Some(key) = best_key else {
            stream.pending = None;
            return Ok(());
        };
        if let Some(hot) = stream.hot_head.as_ref()
            && hot.key() == key
        {
            stream.pending = Some(hot.clone());
            return Ok(());
        }
        let mut found: Option<Candidate> = None;
        for block in &stream.block_streams {
            let Some(head) = &block.head else {
                continue;
            };
            if head.key() == key {
                if found.is_some() {
                    return Err(D11Error::Corrupt("duplicate block head key within owner"));
                }
                found = Some(Candidate {
                    source_id: stream.owner.source_id().to_owned(),
                    source_key: stream.source_key,
                    grant_binding: stream.grant_binding,
                    observed_at: head.observed_at,
                    event_id: head.event_id.clone(),
                    revision: head.revision,
                    history_sequence: head.history_sequence,
                    worker_id: head.worker_id.clone(),
                    turn_id: head.turn_id.clone(),
                    operation_id: head.operation_id.clone(),
                    event_digest: head.event_digest,
                    tombstone: head.tombstone,
                    payload: CandidatePayload::Block(head.observation.clone()),
                });
            }
        }
        let Some(candidate) = found else {
            return Err(D11Error::Corrupt("selected block head is missing"));
        };
        stream.pending = Some(candidate);
        return Ok(());
    }
}

fn take_pending(
    _engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
) -> Result<Candidate, D11Error> {
    let candidate = stream
        .pending
        .take()
        .ok_or(D11Error::Corrupt("pending candidate missing"))?;
    match candidate.payload {
        CandidatePayload::Hot => {
            let head = stream
                .hot_head
                .take()
                .ok_or(D11Error::Corrupt("pending hot head missing"))?;
            if head.key() != candidate.key() {
                return Err(D11Error::Corrupt("pending hot head key mismatch"));
            }
            stream.hot_cursor = Some(candidate.key());
        }
        CandidatePayload::Block(_) => {
            let mut found = false;
            for block in &mut stream.block_streams {
                if let Some(head) = &block.head
                    && head.key() == candidate.key()
                {
                    block.head = None;
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(D11Error::Corrupt("pending block head missing"));
            }
        }
    }
    Ok(candidate)
}

fn ensure_old_buffer(
    engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
    budget: StatementVmBudget<'_, '_>,
) -> Result<Option<RecordKey>, D11Error> {
    if let Some(front) = stream.old_buffer.front() {
        return Ok(Some(front.high.clone()));
    }
    if stream.old_exhausted {
        return Ok(None);
    }
    let available_units = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    let available_entries = engine
        .budgets
        .max_directory_entries
        .saturating_sub(engine.work.directory_entries);
    if available_units < 2 || available_entries == 0 {
        return Err(D11Error::BudgetIncomplete);
    }
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::DirectoryProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let available_after_probe = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    let limit = engine
        .budgets
        .max_directory_page
        .min(available_entries)
        .min(available_after_probe);
    if limit == 0 {
        return Err(D11Error::BudgetIncomplete);
    }
    let mut params = Vec::new();
    push_owner_params(&mut params, stream, Some(engine.snapshot.history_watermark));
    let mut conditions = String::new();
    if let Some(condition) = stream.bound.push_full_old_sql(
        "high_observed_at_unix_ns",
        "high_event_id",
        "high_revision",
        &mut params,
    ) {
        conditions.push_str(" AND ");
        conditions.push_str(&condition);
    }
    if let Some((cursor_key, cursor_block_id)) = &stream.old_cursor {
        params.push(Value::Integer(cursor_key.observed_at));
        params.push(Value::Text(cursor_key.event_id.clone()));
        params.push(Value::Integer(cursor_key.revision));
        params.push(Value::Integer(*cursor_block_id));
        conditions.push_str(
            " AND (high_observed_at_unix_ns, high_event_id COLLATE BINARY, high_revision, block_id) < (? COLLATE BINARY, ? COLLATE BINARY, ?, ?)",
        );
    }
    params.push(Value::Integer(limit as i64));
    let sql = format!(
        "SELECT {DIRECTORY_SELECT_COLUMNS} FROM d11_directory
         WHERE {OWNER_SQL} AND min_history_sequence <= ?{conditions}
         ORDER BY high_observed_at_unix_ns DESC, high_event_id COLLATE BINARY DESC,
                  high_revision DESC, block_id DESC
         LIMIT ?"
    );
    let rows: Vec<DirectoryEntry> = {
        let mut statement = engine.transaction.prepare(&sql)?;
        let mapped =
            statement.query_map(params_from_iter(params.iter()), directory_entry_from_row)?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        rows
    };
    check_vm(budget)?;
    if rows.len() > limit {
        return Err(D11Error::Corrupt("directory page exceeded bounded limit"));
    }
    for entry in &rows {
        validate_directory_entry(entry, stream)?;
        if !charge_locator(
            &mut engine.work,
            engine.max_locator_work_units,
            LocatorKind::DirectoryEntry,
        ) {
            return Err(D11Error::BudgetIncomplete);
        }
    }
    if let Some(last) = rows.last() {
        stream.old_cursor = Some((last.high.clone(), last.block_id));
    }
    let exhausted = rows.len() < limit;
    if rows.is_empty() {
        stream.old_exhausted = true;
        return Ok(None);
    }
    let front = rows[0].high.clone();
    stream.old_buffer = rows.into();
    if exhausted {
        stream.old_exhausted = true;
    }
    Ok(Some(front))
}

fn load_overlap_blocks(
    engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
    budget: StatementVmBudget<'_, '_>,
) -> Result<(), D11Error> {
    if stream.overlap_loaded {
        return Ok(());
    }
    if matches!(stream.bound, OwnerBound::None) {
        stream.overlap_loaded = true;
        return Ok(());
    }
    let available_units = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    if available_units < 2 {
        return Err(D11Error::BudgetIncomplete);
    }
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::OverlapProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let available_after_probe = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    let max_overlap = engine.budgets.max_overlap_blocks;
    let limit = max_overlap
        .checked_add(1)
        .ok_or(D11Error::Invalid("overlap bound overflow"))?
        .min(available_after_probe);
    if limit == 0 {
        return Err(D11Error::BudgetIncomplete);
    }
    let mut params = Vec::new();
    push_owner_params(&mut params, stream, Some(engine.snapshot.history_watermark));
    let mut conditions = String::new();
    if let Some(condition) = stream.bound.push_overlap_low_sql(
        "low_observed_at_unix_ns",
        "low_event_id",
        "low_revision",
        &mut params,
    ) {
        conditions.push_str(" AND ");
        conditions.push_str(&condition);
    }
    if let Some(condition) = stream.bound.push_overlap_high_sql(
        "high_observed_at_unix_ns",
        "high_event_id",
        "high_revision",
        &mut params,
    ) {
        conditions.push_str(" AND ");
        conditions.push_str(&condition);
    }
    params.push(Value::Integer(limit as i64));
    let sql = format!(
        "SELECT {DIRECTORY_SELECT_COLUMNS} FROM d11_directory
         WHERE {OWNER_SQL} AND min_history_sequence <= ?{conditions}
         ORDER BY low_observed_at_unix_ns DESC, low_event_id COLLATE BINARY DESC,
                  low_revision DESC, block_id DESC
         LIMIT ?"
    );
    let rows: Vec<DirectoryEntry> = {
        let mut statement = engine.transaction.prepare(&sql)?;
        let mapped =
            statement.query_map(params_from_iter(params.iter()), directory_entry_from_row)?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        rows
    };
    check_vm(budget)?;
    if rows.len() > max_overlap {
        return Err(D11Error::OverlapFanoutExceeded { limit: max_overlap });
    }
    if rows.len() == limit && limit <= max_overlap {
        return Err(D11Error::BudgetIncomplete);
    }
    for entry in &rows {
        validate_directory_entry(entry, stream)?;
        if !charge_locator(
            &mut engine.work,
            engine.max_locator_work_units,
            LocatorKind::OverlapEntry,
        ) {
            return Err(D11Error::BudgetIncomplete);
        }
    }
    let mut blocks = Vec::with_capacity(rows.len());
    for entry in &rows {
        blocks.push(read_directory_block(engine, stream, entry, budget)?);
    }
    stream.block_streams.extend(blocks);
    stream.overlap_loaded = true;
    Ok(())
}

fn read_directory_block(
    engine: &mut RangeEngine<'_, '_>,
    stream: &OwnerStream,
    entry: &DirectoryEntry,
    budget: StatementVmBudget<'_, '_>,
) -> Result<BlockStream, D11Error> {
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::BlockMetadataProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let metadata: Option<(i64, i64)> = engine
        .transaction
        .query_row(
            "SELECT record_count, uncompressed_len FROM agenturm_evidence_blocks
             WHERE block_id = ?1",
            [entry.block_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    check_vm(budget)?;
    let (record_count, uncompressed_len) =
        metadata.ok_or(D11Error::Corrupt("directory block metadata is missing"))?;
    if !(1..=MAX_BLOCK_RECORDS as i64).contains(&record_count) || uncompressed_len <= 0 {
        return Err(D11Error::Corrupt(
            "directory block metadata is out of bounds",
        ));
    }
    let record_count = record_count as usize;
    let uncompressed_len = usize::try_from(uncompressed_len)
        .map_err(|_| D11Error::Corrupt("block uncompressed length overflow"))?;
    if uncompressed_len > MAX_BLOCK_UNCOMPRESSED_BYTES
        || record_count
            > engine
                .budgets
                .max_decoded_records
                .saturating_sub(engine.work.decoded_records)
        || uncompressed_len
            > engine
                .budgets
                .max_decoded_bytes
                .saturating_sub(engine.work.decoded_bytes)
        || engine.work.block_reads >= engine.budgets.max_block_reads
    {
        return Err(D11Error::BudgetIncomplete);
    }
    let block = evidence_blocks::read_evidence_block_by_id_v5_in(
        engine.transaction,
        &stream.owner,
        entry.block_id,
        budget,
    )?;
    check_vm(budget)?;
    if block.block_id != entry.block_id
        || block.owner != stream.owner
        || block.frame_version != 1
        || block.codec_id != 1
        || block.record_count != record_count
        || block.uncompressed_len != uncompressed_len
        || block.records.len() != record_count
        || block.stored_frame_bytes != evidence_codec::HEADER_BYTES + block.compressed_len
        || block.compressed_len == 0
        || block.compressed_len > evidence_codec::MAX_BLOCK_COMPRESSED_BYTES
    {
        return Err(D11Error::Corrupt(
            "decoded block does not match directory metadata",
        ));
    }
    engine.work.decoded_records += record_count;
    engine.work.decoded_bytes += uncompressed_len;
    engine.work.block_reads += 1;
    engine.work.max_decoded_block_frame_bytes = engine
        .work
        .max_decoded_block_frame_bytes
        .max(block.stored_frame_bytes);
    engine.work.max_decoded_block_uncompressed_bytes = engine
        .work
        .max_decoded_block_uncompressed_bytes
        .max(uncompressed_len);
    let mut parsed_records = Vec::with_capacity(record_count);
    let mut low: Option<RecordKey> = None;
    let mut high: Option<RecordKey> = None;
    let mut min_sequence = u64::MAX;
    let mut max_sequence = 0u64;
    for record_bytes in &block.records {
        let parsed = parse_record_bytes(
            stream.owner.source_id(),
            stream.owner.session_id(),
            record_bytes,
        )?;
        let key = parsed.key();
        if low
            .as_ref()
            .is_none_or(|current| key.cmp_owner(current) == Ordering::Less)
        {
            low = Some(key.clone());
        }
        if high
            .as_ref()
            .is_none_or(|current| key.cmp_owner(current) == Ordering::Greater)
        {
            high = Some(key);
        }
        min_sequence = min_sequence.min(parsed.history_sequence);
        max_sequence = max_sequence.max(parsed.history_sequence);
        if parsed.history_sequence <= engine.snapshot.history_watermark as u64 {
            parsed_records.push(parsed);
        }
    }
    let low = low.ok_or(D11Error::Corrupt("decoded block has no records"))?;
    let high = high.ok_or(D11Error::Corrupt("decoded block has no records"))?;
    if low != entry.low
        || high != entry.high
        || min_sequence != entry.min_sequence
        || max_sequence != entry.max_sequence
        || block.first_observed_at_unix_ns != entry.low.observed_at as u64
        || block.last_observed_at_unix_ns != entry.high.observed_at as u64
    {
        return Err(D11Error::Corrupt(
            "decoded block boundaries do not match sparse directory entry",
        ));
    }
    parsed_records.sort_by(|left, right| right.key().cmp_owner(&left.key()));
    for window in parsed_records.windows(2) {
        if window[0].key() == window[1].key() {
            return Err(D11Error::Corrupt("block contains duplicate slot key"));
        }
    }
    Ok(BlockStream {
        block_id: entry.block_id,
        records: parsed_records.into(),
        head: None,
    })
}

fn refresh_hot_head(
    engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
    budget: StatementVmBudget<'_, '_>,
) -> Result<(), D11Error> {
    if stream.hot_head.is_some() || stream.hot_exhausted {
        return Ok(());
    }
    let available_units = engine
        .max_locator_work_units
        .saturating_sub(engine.work.locator_work_units);
    if available_units < 2 {
        return Err(D11Error::BudgetIncomplete);
    }
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::HotProbe,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    let mut params = Vec::new();
    push_owner_params(&mut params, stream, Some(engine.snapshot.history_watermark));
    let mut conditions = String::new();
    if let Some(condition) =
        stream
            .bound
            .push_accept_sql("observed_at_unix_ns", "event_id", "revision", &mut params)
    {
        conditions.push_str(" AND ");
        conditions.push_str(&condition);
    }
    if let Some(cursor) = &stream.hot_cursor {
        params.push(Value::Integer(cursor.observed_at));
        params.push(Value::Text(cursor.event_id.clone()));
        params.push(Value::Integer(cursor.revision));
        conditions.push_str(
            " AND (observed_at_unix_ns, event_id COLLATE BINARY, revision) < (? COLLATE BINARY, ? COLLATE BINARY, ?)",
        );
    }
    let sql = format!(
        "SELECT event_id, revision, history_sequence, observed_at_unix_ns, state,
                worker_id, turn_id, operation_id, event_digest
         FROM d11_hot_rows
         WHERE {OWNER_SQL} AND history_sequence <= ?{conditions}
         ORDER BY observed_at_unix_ns DESC, event_id COLLATE BINARY DESC, revision DESC
         LIMIT 1"
    );
    type HotHeadRow = (
        String,
        i64,
        i64,
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<u8>,
    );
    let row: Option<HotHeadRow> = {
        let mut statement = engine.transaction.prepare(&sql)?;
        statement
            .query_row(params_from_iter(params.iter()), |row| {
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
            })
            .optional()?
    };
    check_vm(budget)?;
    let Some((
        event_id,
        revision,
        history_sequence,
        observed_at,
        state,
        worker_id,
        turn_id,
        operation_id,
        event_digest,
    )) = row
    else {
        stream.hot_exhausted = true;
        return Ok(());
    };
    if !charge_locator(
        &mut engine.work,
        engine.max_locator_work_units,
        LocatorKind::HotRow,
    ) {
        return Err(D11Error::BudgetIncomplete);
    }
    if !(0..=u32::MAX as i64).contains(&revision)
        || history_sequence <= 0
        || history_sequence > engine.snapshot.history_watermark
        || observed_at < 0
        || !matches!(state.as_str(), "live" | "tombstone")
    {
        return Err(D11Error::Corrupt("hot head row metadata is invalid"));
    }
    let event_digest: [u8; 32] = event_digest
        .try_into()
        .map_err(|_| D11Error::Corrupt("hot head digest length invalid"))?;
    validate_identifier("event_id", &event_id, MAX_EVENT_ID_BYTES)
        .map_err(|_| D11Error::Corrupt("hot head event_id invalid"))?;
    stream.hot_head = Some(Candidate {
        source_id: stream.owner.source_id().to_owned(),
        source_key: stream.source_key,
        grant_binding: stream.grant_binding,
        observed_at,
        event_id,
        revision: revision as u32,
        history_sequence: history_sequence as u64,
        worker_id,
        turn_id,
        operation_id,
        event_digest,
        tombstone: state == "tombstone",
        payload: CandidatePayload::Hot,
    });
    Ok(())
}

fn peek_block_head(
    engine: &mut RangeEngine<'_, '_>,
    stream: &mut OwnerStream,
    block_index: usize,
) -> Result<bool, D11Error> {
    let block = &mut stream.block_streams[block_index];
    if block.head.is_some() {
        return Ok(false);
    }
    loop {
        let Some(front) = block.records.front() else {
            return Ok(true);
        };
        let key = front.key();
        if !charge_locator(
            &mut engine.work,
            engine.max_locator_work_units,
            LocatorKind::BlockHeadEntry,
        ) {
            return Err(D11Error::BudgetIncomplete);
        }
        let record = block
            .records
            .pop_front()
            .ok_or(D11Error::Corrupt("block record disappeared"))?;
        if stream.bound.accepts(&key) {
            block.head = Some(record);
            return Ok(false);
        }
    }
}

pub(crate) fn query_ranges_in<F>(
    transaction: &Transaction<'_>,
    query: &RangeHistoryQuery<'_>,
    snapshot: RangeSnapshot,
    mut project: F,
) -> Result<RangeHistoryResult, D11Error>
where
    F: FnMut(&Observation) -> bool,
{
    validate_query(query, &snapshot)?;
    if query.authorized_owners.is_empty() {
        return Ok(empty_result(snapshot.snapshot_id));
    }
    let connection: &Connection = transaction;
    let pager_scope =
        PagerPageScope::start(connection).map_err(|error| D11Error::Metrics(error.to_string()))?;
    let vm_scope = StatementVmScope::start(connection)
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let budget = StatementVmBudget::new(&vm_scope, query.budgets.max_vm_steps);
    let progress_guard =
        PagerProgressGuard::install(connection, query.budgets.max_pager_page_acquisitions)
            .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let mut engine = RangeEngine::new(transaction, snapshot.clone(), query.budgets.clone());
    let run_result = engine.run(query, budget, &pager_scope, &mut project);
    let progress = progress_guard
        .snapshot()
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let vm_snapshot = vm_scope
        .snapshot()
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    drop(progress_guard);
    match run_result {
        Ok(()) => {}
        Err(D11Error::BudgetIncomplete) => {
            engine.budget_incomplete = true;
        }
        Err(D11Error::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
            if error.code == rusqlite::ErrorCode::OperationInterrupted
                && progress.stopped.is_some() =>
        {
            engine.budget_incomplete = true;
        }
        Err(error) => return Err(error),
    }
    engine.work.sqlite_vm_steps = vm_snapshot.vm_steps;
    engine.work.completed_sql_statements = vm_snapshot.completed_statements;
    engine.work.progress_callbacks = progress.progress_callbacks;
    engine.work.pager_page_acquisitions = progress.pager.page_acquisitions();
    engine.work.pager_cache_misses = progress.pager.cache_misses;
    engine.work.pager_page_acquisition_overshoot = progress
        .pager
        .page_acquisitions()
        .saturating_sub(query.budgets.max_pager_page_acquisitions);
    engine.budget_incomplete |= progress.stopped.is_some();
    let final_pager = pager_scope
        .snapshot()
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    engine.work.pager_page_acquisitions = final_pager.page_acquisitions();
    engine.work.pager_cache_misses = final_pager.cache_misses;
    engine.work.pager_page_acquisition_overshoot = final_pager
        .page_acquisitions()
        .saturating_sub(query.budgets.max_pager_page_acquisitions);
    if final_pager.page_acquisitions() > query.budgets.max_pager_page_acquisitions
        || vm_snapshot.vm_steps > query.budgets.max_vm_steps
    {
        engine.budget_incomplete = true;
    }
    let extra_row = engine.observations.len() > query.limit;
    if extra_row {
        engine.observations.truncate(query.limit);
    }
    engine.observations.reverse();
    let coverage = if engine.budget_incomplete {
        let before = engine
            .observations
            .first()
            .map(|observation| ObservationPosition {
                observed_at_unix_ns: observation.observed_at_unix_ns,
                harness_id: observation.harness_id.as_str().to_owned(),
                event_id: observation.event_id.clone(),
                revision: observation.revision,
                snapshot_id: snapshot.snapshot_id,
            })
            .or(engine.last_processed);
        let Some(before) = before else {
            return Err(D11Error::UnsafeResume(
                "bounded read stopped before advancing a continuation cursor",
            ));
        };
        RangeCoverage::Incomplete {
            snapshot_id: snapshot.snapshot_id,
            before: Some(before),
        }
    } else {
        RangeCoverage::Complete
    };
    let has_more = extra_row || engine.budget_incomplete;
    Ok(RangeHistoryResult {
        page: ObservationPage {
            observations: engine.observations,
            has_more,
            snapshot_id: snapshot.snapshot_id,
        },
        coverage,
        work: engine.work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_grant::ContentKind;

    use super::tiered_history::{
        Coverage as V5Coverage, ReadBudgets as V5ReadBudgets, ResolvedCompactSnapshot,
        TieredHistoryQuery, TieredHistoryResult, query_v5_in,
    };
    use crate::{
        ObservationBatch, ObservationIdentity as StoredIdentity, Store, StoredObservation,
        StoredScope,
    };
    use agenturm_kernel::ObservationQuery;

    const SESSION: &str = "session-a";
    const WORKER_A: &str = "worker-a";
    const WORKER_B: &str = "worker-b";
    const TURN_A: &str = "turn-a";
    const V5_DOMAIN: &str = "d11-v5-control-domain";

    fn test_grant(
        connection: &Connection,
        source_key: i64,
        source: &str,
        session: Option<&str>,
        tag: u8,
    ) -> RangeGrantHandle {
        register_d11_source(connection, source_key, source).expect("register D11 source");
        let scope = ContentGrantScope::new(
            ExtensionId::parse(source.to_owned()).expect("valid test source"),
            ContentKind::CodexEditDetail,
            [tag; 32],
        );
        persist_range_grant(connection, &scope, session.map(str::to_owned), 1, [tag; 16])
            .expect("persist D11 range grant")
    }

    fn owner_for(connection: &Connection, handle: &RangeGrantHandle) -> EvidenceOwner {
        authenticate_range_grant(connection, handle)
            .expect("authenticate D11 range grant")
            .owner
    }

    fn observation_for(
        source: &str,
        session: Option<&str>,
        event_id: &str,
        revision: u32,
        observed_at: u64,
        worker: Option<&str>,
        turn: Option<&str>,
        category: &str,
    ) -> Observation {
        Observation {
            harness_id: ExtensionId::parse(source.to_owned()).expect("valid source"),
            event_id: event_id.to_owned(),
            revision,
            identity: ObservationIdentity {
                scope: if session.is_some() {
                    ObservationScope::Session
                } else {
                    ObservationScope::Source
                },
                session_id: session.map(str::to_owned),
                worker_id: worker.map(str::to_owned),
                turn_id: turn.map(str::to_owned),
                operation_id: None,
            },
            observed_at_unix_ns: observed_at,
            kind: ObservationKind::Activity {
                category: category.to_owned(),
            },
        }
    }

    fn live_input(observation: &Observation, sequence: u64) -> D11RecordInput {
        D11RecordInput::live(observation, sequence)
    }

    fn snapshot(watermark: u64) -> RangeSnapshot {
        RangeSnapshot {
            snapshot_id: ReadSnapshot::new(watermark, None),
            history_watermark: watermark as i64,
        }
    }

    fn base_query<'a>(
        owners: &'a [EvidenceOwner],
        limit: usize,
        before: Option<&'a ObservationPosition>,
        budgets: RangeReadBudgets,
    ) -> RangeHistoryQuery<'a> {
        RangeHistoryQuery {
            limit,
            snapshot_id: None,
            source_id: None,
            session_id: None,
            turn_id: None,
            worker_filter: None,
            before,
            authorized_owners: owners,
            latest_revision_only: false,
            budgets,
        }
    }

    fn execute_page(
        connection: &Connection,
        query: &RangeHistoryQuery<'_>,
        snapshot: &RangeSnapshot,
    ) -> Result<RangeHistoryResult, D11Error> {
        let transaction = connection
            .unchecked_transaction()
            .expect("begin D11 read transaction");
        let result = query_ranges_in(&transaction, query, snapshot.clone(), |_| true)?;
        transaction.commit().expect("commit D11 read transaction");
        Ok(result)
    }

    struct PageRun {
        pages: Vec<ObservationPage>,
        works: Vec<RangeWork>,
        coverages: Vec<RangeCoverage>,
    }

    fn read_all_pages(
        connection: &Connection,
        owners: &[EvidenceOwner],
        limit: usize,
        snapshot: &RangeSnapshot,
        latest_only: bool,
        budgets: RangeReadBudgets,
    ) -> PageRun {
        let mut cursor: Option<ObservationPosition> = None;
        let mut run = PageRun {
            pages: Vec::new(),
            works: Vec::new(),
            coverages: Vec::new(),
        };
        for _ in 0..(limit.max(1) + 4_096) {
            let mut query = base_query(owners, limit, cursor.as_ref(), budgets.clone());
            query.snapshot_id = Some(snapshot.snapshot_id);
            query.latest_revision_only = latest_only;
            let result = match execute_page(connection, &query, snapshot) {
                Ok(result) => result,
                Err(error) => panic!(
                    "read D11 page limit={limit} page={} error={error:?}",
                    run.pages.len()
                ),
            };
            let has_more = result.page.has_more;
            let next_cursor = match &result.coverage {
                RangeCoverage::Incomplete { before, .. } if before.is_some() => before.clone(),
                _ => result.page.older_position(),
            };
            cursor = if has_more { next_cursor } else { None };
            run.pages.push(result.page);
            run.works.push(result.work);
            run.coverages.push(result.coverage);
            if !has_more {
                break;
            }
            assert!(
                cursor.is_some(),
                "incomplete D11 page must expose a continuation cursor"
            );
        }
        run
    }

    fn stored_observation(observation: &Observation) -> StoredObservation {
        StoredObservation {
            event_id: observation.event_id.clone(),
            revision: observation.revision,
            identity: StoredIdentity {
                scope: match observation.identity.scope {
                    ObservationScope::Source => StoredScope::Source,
                    ObservationScope::Session => StoredScope::Session,
                },
                session_id: observation.identity.session_id.clone(),
                worker_id: observation.identity.worker_id.clone(),
                turn_id: observation.identity.turn_id.clone(),
                operation_id: observation.identity.operation_id.clone(),
            },
            observed_at_unix_ns: observation.observed_at_unix_ns,
            kind: match &observation.kind {
                ObservationKind::Activity { category } => crate::ObservationKind::Activity {
                    category: category.clone(),
                },
                other => panic!("unsupported test observation kind {other:?}"),
            },
        }
    }

    fn a03_pages(store: &Store, limit: usize) -> Vec<ObservationPage> {
        let first = store
            .query_observations(&ObservationQuery::latest(limit))
            .expect("read initial A03 page");
        let snapshot_id = first.snapshot_id;
        let mut cursor = first.older_position();
        let mut pages = vec![first];
        while let Some(before) = cursor {
            let query = ObservationQuery {
                before: Some(before),
                snapshot_id: Some(snapshot_id),
                ..ObservationQuery::latest(limit)
            };
            let page = store
                .query_observations(&query)
                .expect("read continuation A03 page");
            cursor = page.older_position();
            let has_more = page.has_more;
            pages.push(page);
            if !has_more {
                break;
            }
        }
        pages
    }

    fn concatenated_oldest_first(pages: &[ObservationPage]) -> Vec<Observation> {
        let mut rows = Vec::new();
        for page in pages.iter().rev() {
            rows.extend(page.observations.iter().cloned());
        }
        rows
    }

    fn observation_position(
        observation: &Observation,
        snapshot_id: ReadSnapshot,
    ) -> ObservationPosition {
        ObservationPosition {
            observed_at_unix_ns: observation.observed_at_unix_ns,
            harness_id: observation.harness_id.as_str().to_owned(),
            event_id: observation.event_id.clone(),
            revision: observation.revision,
            snapshot_id,
        }
    }

    fn large_budgets() -> RangeReadBudgets {
        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_locator_work_units = 20_000;
        budgets.max_vm_steps = 1_000_000;
        budgets.max_pager_page_acquisitions = 100_000;
        budgets
    }

    fn assert_resume_completes(
        connection: &Connection,
        owners: &[EvidenceOwner],
        expected: &[Observation],
        limit: usize,
        snapshot: &RangeSnapshot,
        latest_only: bool,
        source_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
        turn_id: Option<&str>,
        first: RangeHistoryResult,
        label: &str,
    ) -> RangeWork {
        let RangeCoverage::Incomplete {
            before: Some(before),
            ..
        } = &first.coverage
        else {
            panic!("{label}: expected incomplete coverage with a cursor");
        };
        assert!(
            first.page.has_more,
            "{label}: partial page must have has_more"
        );
        assert!(
            !first.page.observations.is_empty(),
            "{label}: productive interruption must include observations"
        );
        assert_eq!(
            before,
            &observation_position(
                first
                    .page
                    .observations
                    .first()
                    .expect("non-empty first page"),
                snapshot.snapshot_id
            ),
            "{label}: coverage cursor must equal the oldest emitted page row"
        );
        assert_eq!(
            first.page.older_position().as_ref(),
            Some(before),
            "{label}: page continuation must match coverage continuation"
        );
        let mut pages = vec![first.page];
        let mut works = vec![first.work];
        let mut cursor = Some(before.clone());
        for _ in 0..(expected.len() + 16) {
            let Some(before) = cursor.as_ref() else {
                break;
            };
            let mut query = base_query(owners, limit, Some(before), large_budgets());
            query.snapshot_id = Some(snapshot.snapshot_id);
            query.latest_revision_only = latest_only;
            query.source_id = source_id;
            query.worker_filter = worker_filter;
            query.turn_id = turn_id;
            let result = execute_page(connection, &query, snapshot)
                .unwrap_or_else(|error| panic!("{label}: resume failed: {error:?}"));
            let has_more = result.page.has_more;
            let next_cursor = match &result.coverage {
                RangeCoverage::Incomplete {
                    before: Some(before),
                    ..
                } => Some(before.clone()),
                _ => result.page.older_position(),
            };
            pages.push(result.page);
            works.push(result.work);
            if !has_more {
                break;
            }
            cursor = next_cursor;
            assert!(cursor.is_some(), "{label}: continuation cursor disappeared");
        }
        let actual = concatenated_oldest_first(&pages);
        assert_eq!(actual, expected, "{label}: resumed concatenation mismatch");
        let mut seen = BTreeSet::new();
        for row in &actual {
            assert!(
                seen.insert((
                    row.harness_id.as_str().to_owned(),
                    row.event_id.clone(),
                    row.revision
                )),
                "{label}: resumed read returned a duplicate row"
            );
            if let Some(source_id) = source_id {
                assert_eq!(row.harness_id.as_str(), source_id, "{label}: scope leak");
            }
            if let Some(Some(worker)) = worker_filter {
                assert_eq!(
                    row.identity.worker_id.as_deref(),
                    Some(worker),
                    "{label}: worker scope leak"
                );
            }
            if let Some(turn) = turn_id {
                assert_eq!(
                    row.identity.turn_id.as_deref(),
                    Some(turn),
                    "{label}: turn scope leak"
                );
            }
        }
        assert_eq!(seen.len(), expected.len(), "{label}: resume dropped rows");
        let candidate_keys: usize = works.iter().map(|work| work.candidate_keys).sum();
        assert!(candidate_keys >= expected.len());
        works[0].clone()
    }

    fn interrupt_with_budget(
        connection: &Connection,
        owners: &[EvidenceOwner],
        expected: &[Observation],
        limit: usize,
        snapshot: &RangeSnapshot,
        latest_only: bool,
        budgets: RangeReadBudgets,
        label: &str,
    ) -> RangeWork {
        let mut query = base_query(owners, limit, None, budgets);
        query.snapshot_id = Some(snapshot.snapshot_id);
        query.latest_revision_only = latest_only;
        let result = execute_page(connection, &query, snapshot)
            .unwrap_or_else(|error| panic!("{label}: first page failed: {error:?}"));
        assert!(
            matches!(result.coverage, RangeCoverage::Incomplete { .. }),
            "{label}: expected incomplete coverage"
        );
        assert!(
            result.page.observations.len() < expected.len(),
            "{label}: budget should stop before all rows"
        );
        let rows = result.page.observations.len();
        let work = assert_resume_completes(
            connection,
            owners,
            expected,
            limit,
            snapshot,
            latest_only,
            None,
            None,
            None,
            result,
            label,
        );
        println!(
            "D11_RESUME_BUDGET label={label} partial_rows={rows} locator_units={} vm_steps={} pager={} block_reads={} decoded_records={} latest_rows={}",
            work.locator_work_units,
            work.sqlite_vm_steps,
            work.pager_page_acquisitions,
            work.block_reads,
            work.decoded_records,
            work.latest_revision_rows,
        );
        work
    }

    fn sweep_partial_resume(
        connection: &Connection,
        owners: &[EvidenceOwner],
        expected: &[Observation],
        limit: usize,
        snapshot: &RangeSnapshot,
        latest_only: bool,
        label: &str,
        limits: &[usize],
        adjust: impl Fn(&mut RangeReadBudgets, usize),
    ) {
        let mut saw_unsafe = false;
        let mut saw_partial = false;
        for &value in limits {
            let mut budgets = large_budgets();
            adjust(&mut budgets, value);
            let mut query = base_query(owners, limit, None, budgets);
            query.snapshot_id = Some(snapshot.snapshot_id);
            query.latest_revision_only = latest_only;
            match execute_page(connection, &query, snapshot) {
                Err(D11Error::UnsafeResume(_)) => {
                    saw_unsafe = true;
                }
                Err(error) => panic!("{label} budget={value}: unexpected error {error:?}"),
                Ok(result) => {
                    if matches!(result.coverage, RangeCoverage::Incomplete { .. })
                        && result.page.has_more
                        && !result.page.observations.is_empty()
                        && result.page.observations.len() < expected.len()
                    {
                        let rows = result.page.observations.len();
                        let work = assert_resume_completes(
                            connection,
                            owners,
                            expected,
                            limit,
                            snapshot,
                            latest_only,
                            None,
                            None,
                            None,
                            result,
                            &format!("{label}:{value}"),
                        );
                        println!(
                            "D11_RESUME_SWEEP label={label} budget={value} partial_rows={rows} locator_units={} vm_steps={} pager={} overshoot={} unsafe_seen={saw_unsafe}",
                            work.locator_work_units,
                            work.sqlite_vm_steps,
                            work.pager_page_acquisitions,
                            work.pager_page_acquisition_overshoot,
                        );
                        saw_partial = true;
                        break;
                    }
                }
            }
        }
        assert!(
            saw_partial,
            "{label}: budget sweep found no productive partial page"
        );
    }

    struct ResumeFixture {
        connection: Connection,
        alpha_grant: RangeGrantHandle,
        beta_grant: RangeGrantHandle,
        alpha_owner: EvidenceOwner,
        beta_owner: EvidenceOwner,
        block_c: i64,
    }

    fn setup_resume_fixture() -> ResumeFixture {
        let connection = Connection::open_in_memory().expect("open D11 resume fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let alpha_grant = test_grant(&connection, 2, "harness.alpha", Some(SESSION), 11);
        let beta_grant = test_grant(&connection, 1, "harness.beta", Some(SESSION), 12);
        let alpha_owner = owner_for(&connection, &alpha_grant);
        let beta_owner = owner_for(&connection, &beta_grant);
        let live = |sequence: u64,
                    source: &str,
                    event_id: &str,
                    revision: u32,
                    observed_at: u64,
                    worker: &str,
                    category: &str| {
            D11RecordInput::live(
                &observation_for(
                    source,
                    Some(SESSION),
                    event_id,
                    revision,
                    observed_at,
                    Some(worker),
                    None,
                    category,
                ),
                sequence,
            )
        };
        // Insert blocks in reverse priority order so block_id insertion order
        // opposes historical time order.
        let block_c = write_archive_block(
            &connection,
            &alpha_grant,
            &[live(7, "harness.alpha", "e07", 0, 700, "w1", "c07")],
            12,
            1_000,
        )
        .expect("write block C");
        write_archive_block(
            &connection,
            &alpha_grant,
            &[
                live(6, "harness.alpha", "e06", 0, 600, "w1", "c06"),
                live(5, "harness.alpha", "e05", 0, 500, "w1", "c05"),
            ],
            12,
            1_000,
        )
        .expect("write block B");
        write_archive_block(
            &connection,
            &alpha_grant,
            &[
                live(4, "harness.alpha", "e04", 0, 400, "w1", "c04"),
                live(1, "harness.alpha", "e01", 0, 100, "w1", "c01"),
                live(3, "harness.alpha", "e03", 0, 300, "w1", "c03"),
                live(2, "harness.alpha", "e02", 0, 200, "w1", "c02"),
            ],
            12,
            1_000,
        )
        .expect("write block A");
        for (sequence, event_id, time, category) in [
            (8u64, "e08", 800u64, "c08"),
            (9, "e09", 900, "c09"),
            (10, "e10", 1_000, "c10"),
        ] {
            write_hot_record(
                &connection,
                &alpha_grant,
                &live(sequence, "harness.alpha", event_id, 0, time, "w1", category),
            )
            .expect("write alpha hot row");
        }
        write_hot_record(
            &connection,
            &beta_grant,
            &live(11, "harness.beta", "beta-event", 0, 950, "w2", "beta"),
        )
        .expect("write beta hot row");
        // A future correction beyond the pinned watermark; it also gives the
        // event two revision-index rows so latest-only probes cross rows.
        write_hot_record(
            &connection,
            &alpha_grant,
            &live(12, "harness.alpha", "e05", 1, 550, "w1", "corr1"),
        )
        .expect("write future alpha correction");
        assert!(block_c > 0);
        ResumeFixture {
            connection,
            alpha_grant,
            beta_grant,
            alpha_owner,
            beta_owner,
            block_c,
        }
    }

    fn expected_resume_alpha() -> Vec<Observation> {
        (1..=10u64)
            .map(|index| {
                observation_for(
                    "harness.alpha",
                    Some(SESSION),
                    &format!("e{index:02}"),
                    0,
                    index * 100,
                    Some("w1"),
                    None,
                    &format!("c{index:02}"),
                )
            })
            .collect()
    }

    fn dbstat_named_bytes(connection: &Connection, names: &[&str]) -> i64 {
        let placeholders = std::iter::repeat_n("?", names.len())
            .collect::<Vec<_>>()
            .join(",");
        connection
            .query_row(
                &format!(
                    "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name IN ({placeholders})"
                ),
                params_from_iter(names.iter()),
                |row| row.get(0),
            )
            .expect("measure named dbstat bytes")
    }

    fn dbstat_total_bytes(connection: &Connection) -> i64 {
        connection
            .query_row("SELECT COALESCE(SUM(pgsize), 0) FROM dbstat", [], |row| {
                row.get(0)
            })
            .expect("measure total dbstat bytes")
    }

    fn read_all_pages_filtered(
        connection: &Connection,
        owners: &[EvidenceOwner],
        limit: usize,
        snapshot: &RangeSnapshot,
        latest_only: bool,
        worker_filter: Option<Option<&str>>,
        budgets: RangeReadBudgets,
    ) -> Vec<ObservationPage> {
        let mut cursor: Option<ObservationPosition> = None;
        let mut pages = Vec::new();
        for _ in 0..(limit.max(1) + 4_096) {
            let mut query = base_query(owners, limit, cursor.as_ref(), budgets.clone());
            query.snapshot_id = Some(snapshot.snapshot_id);
            query.latest_revision_only = latest_only;
            query.worker_filter = worker_filter;
            let result = execute_page(connection, &query, snapshot)
                .unwrap_or_else(|error| panic!("filtered D11 page failed: {error:?}"));
            let has_more = result.page.has_more;
            let next_cursor = match &result.coverage {
                RangeCoverage::Incomplete {
                    before: Some(before),
                    ..
                } => Some(before.clone()),
                _ => result.page.older_position(),
            };
            pages.push(result.page);
            if !has_more {
                break;
            }
            cursor = next_cursor;
            assert!(cursor.is_some(), "incomplete D11 page missing cursor");
        }
        pages
    }

    struct D11CostFixture {
        connection: Connection,
        grant: RangeGrantHandle,
        owner: EvidenceOwner,
    }

    fn setup_d11_cost_fixture() -> D11CostFixture {
        let connection = Connection::open_in_memory().expect("open D11 cost fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let grant = test_grant(&connection, 2, "harness.alpha", Some(SESSION), 31);
        let owner = owner_for(&connection, &grant);
        let build_chunk = |start: usize| -> Vec<D11RecordInput> {
            (start..start + 128)
                .map(|index| {
                    let event_id = format!("control-event-{index:04}");
                    let worker = if index % 64 == 0 { WORKER_B } else { WORKER_A };
                    let observation = observation_for(
                        "harness.alpha",
                        Some(SESSION),
                        &event_id,
                        0,
                        10_000 - index as u64,
                        Some(worker),
                        Some(TURN_A),
                        &event_id,
                    );
                    D11RecordInput::live(&observation, index as u64 + 1)
                })
                .collect()
        };
        let first = build_chunk(0);
        let second = build_chunk(128);
        write_archive_block(&connection, &grant, &first, 256, 10_000)
            .expect("write cost block one");
        write_archive_block(&connection, &grant, &second, 256, 10_000)
            .expect("write cost block two");
        D11CostFixture {
            connection,
            grant,
            owner,
        }
    }

    struct V5ControlFixture {
        connection: Connection,
        owner: EvidenceOwner,
    }

    fn setup_v5_control_fixture() -> V5ControlFixture {
        let connection = Connection::open_in_memory().expect("open V5 control fixture");
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;
                 CREATE TABLE agenturm_v2_source_keys (
                     source_key INTEGER PRIMARY KEY,
                     source_id BLOB NOT NULL UNIQUE
                 );
                 CREATE TABLE agenturm_v2_session_keys (
                     session_key INTEGER PRIMARY KEY,
                     source_key INTEGER NOT NULL,
                     session_id BLOB NOT NULL,
                     UNIQUE(source_key, session_id)
                 );
                 CREATE TABLE agenturm_history_batches (
                     sequence INTEGER PRIMARY KEY,
                     request_id TEXT NOT NULL UNIQUE
                 );
                 CREATE TABLE agenturm_ingest_receipts (
                     request_id TEXT PRIMARY KEY NOT NULL,
                     source_id TEXT NOT NULL
                 );
                 CREATE TABLE agenturm_observations (
                     source_key INTEGER NOT NULL,
                     event_id TEXT NOT NULL COLLATE BINARY,
                     revision INTEGER NOT NULL,
                     history_sequence INTEGER NOT NULL,
                     event_digest BLOB NOT NULL,
                     scope TEXT NOT NULL,
                     session_key INTEGER,
                     worker_id TEXT,
                     turn_id TEXT,
                     operation_id TEXT,
                     observed_at_unix_ns INTEGER NOT NULL,
                     kind_json TEXT NOT NULL,
                     kind_code INTEGER NOT NULL,
                     state_code INTEGER,
                     PRIMARY KEY(source_key, event_id, revision)
                 );
                 CREATE TABLE agenturm_store_meta (
                     key TEXT PRIMARY KEY NOT NULL,
                     value TEXT NOT NULL
                 );
                 CREATE TABLE agenturm_retention_state (
                     singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                     cutoff_unix_ns INTEGER NOT NULL,
                     snapshot_offset INTEGER NOT NULL,
                     minimum_snapshot_id INTEGER NOT NULL
                 );
                 INSERT INTO agenturm_store_meta(key, value)
                     VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef');
                 INSERT INTO agenturm_retention_state
                     (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
                     VALUES (1, 0, 0, 0);",
            )
            .expect("install V5 control schema");
        connection
            .execute_batch(crate::evidence_blocks::SCHEMA_FRAGMENT)
            .expect("install V5 evidence schema");
        connection
            .execute_batch(crate::evidence_locator::SCHEMA_FRAGMENT)
            .expect("install V5 locator schema");
        connection
            .execute(
                "INSERT INTO agenturm_v2_source_keys(source_key, source_id) VALUES (1, ?1)",
                params!["harness.alpha".as_bytes()],
            )
            .expect("insert V5 source key");
        connection
            .execute(
                "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
                 VALUES (1, 1, ?1)",
                params![SESSION.as_bytes()],
            )
            .expect("insert V5 session key");
        let owner = EvidenceOwner::new("harness.alpha", Some(SESSION.to_owned()), V5_DOMAIN)
            .expect("valid V5 control owner");
        for index in 0..256i64 {
            let event_id = format!("control-event-{index:04}");
            let kind = ObservationKind::Activity {
                category: event_id.clone(),
            };
            let kind_json = serde_json::to_string(&kind).expect("serialize V5 kind");
            let event_digest: [u8; 32] =
                std::array::from_fn(|byte| (index as u8).wrapping_add(byte as u8));
            let request_id = format!("control-request-{}", index + 1);
            let worker = if index % 64 == 0 { WORKER_B } else { WORKER_A };
            let observed_at = 10_000 - index;
            connection
                .execute(
                    "INSERT INTO agenturm_ingest_receipts(request_id, source_id)
                     VALUES (?1, 'harness.alpha')",
                    params![request_id],
                )
                .expect("insert V5 receipt");
            connection
                .execute(
                    "INSERT INTO agenturm_history_batches(sequence, request_id) VALUES (?1, ?2)",
                    params![index + 1, request_id],
                )
                .expect("insert V5 batch");
            connection
                .execute(
                    "INSERT INTO agenturm_observations
                     (source_key, event_id, revision, history_sequence, event_digest,
                      scope, session_key, worker_id, turn_id, operation_id,
                      observed_at_unix_ns, kind_json, kind_code, state_code)
                     VALUES (1, ?1, 0, ?2, ?3, 'session', 1, ?4, ?5, NULL, ?6, ?7, 1, NULL)",
                    params![
                        event_id,
                        index + 1,
                        event_digest.as_slice(),
                        worker,
                        TURN_A,
                        observed_at,
                        kind_json,
                    ],
                )
                .expect("insert V5 observation");
            connection
                .execute(
                    "INSERT INTO agenturm_v4_observation_locators
                     (source_key, session_id, event_id, revision, history_sequence,
                      event_digest, operation_id, observed_at_unix_ns, worker_id,
                      turn_id, state, block_id, record_ordinal, record_digest)
                     VALUES (1, ?1, ?2, 0, ?3, ?4, NULL, ?5, ?6, ?7, 'hot', NULL, NULL, NULL)",
                    params![
                        SESSION,
                        event_id,
                        index + 1,
                        event_digest.as_slice(),
                        observed_at,
                        worker,
                        TURN_A,
                    ],
                )
                .expect("insert V5 hot locator");
        }
        for chunk_start in [0i64, 128] {
            let transaction = connection
                .unchecked_transaction()
                .expect("begin V5 control archive");
            let mut events = Vec::new();
            let mut envelopes = Vec::new();
            for offset in 0..128i64 {
                let index = chunk_start + offset;
                let event_id = format!("control-event-{index:04}");
                type V5ArchiveRow = (
                    i64,
                    Vec<u8>,
                    i64,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    String,
                );
                let row: V5ArchiveRow = transaction
                    .query_row(
                        "SELECT history_sequence, event_digest, observed_at_unix_ns,
                                    worker_id, turn_id, operation_id, kind_json
                             FROM agenturm_observations
                             WHERE source_key = 1 AND event_id = ?1 AND revision = 0",
                        params![event_id],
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
                    .expect("read V5 archive input");
                let event_digest: [u8; 32] = row.1.as_slice().try_into().expect("32-byte digest");
                let envelope = EvidenceEnvelopeV4 {
                    history_sequence: u64::try_from(row.0).expect("positive sequence"),
                    observed_at_unix_ns: u64::try_from(row.2).expect("nonnegative time"),
                    event_id: event_id.clone(),
                    revision: 0,
                    event_digest,
                    worker_id: row.3,
                    turn_id: row.4,
                    operation_id: row.5,
                    payload: row.6.into_bytes(),
                };
                let encoded = envelope.encode().expect("encode V5 envelope");
                envelopes.push(encoded);
                events.push((event_id, 0u32, row.2));
            }
            let records: Vec<EvidenceRecord> = events
                .iter()
                .zip(envelopes.iter())
                .map(|((_, _, time), encoded)| {
                    EvidenceRecord::new(
                        owner.clone(),
                        u64::try_from(*time).expect("nonnegative time"),
                        encoded.clone(),
                    )
                })
                .collect();
            let prepared = crate::evidence_blocks::prepare_evidence_records(&records, 1_000)
                .expect("prepare V5 control block");
            let archived =
                crate::evidence_blocks::insert_prepared_evidence_records_in(&transaction, prepared)
                    .expect("insert V5 control block");
            for (assignment, ((event_id, revision, _), encoded)) in archived
                .assignments
                .iter()
                .zip(events.iter().zip(envelopes.iter()))
            {
                transaction
                    .execute(
                        "UPDATE agenturm_v4_observation_locators
                         SET state = 'archive', block_id = ?4, record_ordinal = ?5,
                             record_digest = ?6
                         WHERE source_key = 1 AND event_id = ?1 AND revision = ?2",
                        params![
                            event_id,
                            i64::from(*revision),
                            1,
                            assignment.block_id,
                            i64::try_from(assignment.slot).expect("small slot"),
                            crate::evidence_locator::record_digest_for_envelope(encoded).as_slice(),
                        ],
                    )
                    .expect("point V5 locator at assigned slot");
                transaction
                    .execute(
                        "DELETE FROM agenturm_observations
                         WHERE source_key = 1 AND event_id = ?1 AND revision = ?2",
                        params![event_id, i64::from(*revision)],
                    )
                    .expect("delete archived V5 hot copy");
            }
            transaction.commit().expect("commit V5 control archive");
        }
        crate::v5_locator_index::install_fresh_schema(&connection)
            .expect("install V5 control locator index");
        V5ControlFixture { connection, owner }
    }

    fn v5_read_budgets(locator: usize, vm: u64, pager: u64) -> V5ReadBudgets {
        V5ReadBudgets {
            max_decoded_records: 512,
            max_decoded_bytes: 4 * 1024 * 1024,
            max_block_reads: 8,
            max_candidate_keys: 4_096,
            max_locator_work_units: Some(locator),
            max_vm_steps: Some(vm),
            max_pager_page_acquisitions: Some(pager),
        }
    }

    fn v5_query<'a>(
        owners: &'a [EvidenceOwner],
        limit: usize,
        before: Option<&'a ObservationPosition>,
        worker_filter: Option<Option<&'a str>>,
        latest_only: bool,
        budgets: V5ReadBudgets,
    ) -> TieredHistoryQuery<'a> {
        TieredHistoryQuery {
            limit,
            snapshot_id: None,
            source_id: None,
            session_id: None,
            turn_id: None,
            worker_filter,
            before,
            authorized_owners: owners,
            latest_revision_only: latest_only,
            budgets,
        }
    }

    fn v5_page(
        connection: &Connection,
        query: &TieredHistoryQuery<'_>,
        watermark: u64,
    ) -> Result<TieredHistoryResult, super::tiered_history::TieredHistoryError> {
        let transaction = connection
            .unchecked_transaction()
            .expect("begin V5 control read");
        let snapshot = ResolvedCompactSnapshot {
            snapshot_id: ReadSnapshot::new(watermark, None),
            history_watermark: i64::try_from(watermark).expect("small watermark"),
        };
        let result = query_v5_in(&transaction, query, snapshot, |_| true);
        transaction.commit().expect("commit V5 control read");
        result
    }

    fn v5_read_all_pages(
        connection: &Connection,
        owners: &[EvidenceOwner],
        limit: usize,
        watermark: u64,
        worker_filter: Option<Option<&str>>,
    ) -> Vec<ObservationPage> {
        let mut cursor: Option<ObservationPosition> = None;
        let mut pages = Vec::new();
        for _ in 0..(limit.max(1) + 4_096) {
            let query = v5_query(
                owners,
                limit,
                cursor.as_ref(),
                worker_filter,
                true,
                v5_read_budgets(1_000_000, 100_000_000, 10_000_000),
            );
            let result = v5_page(connection, &query, watermark)
                .unwrap_or_else(|error| panic!("V5 control page failed: {error}"));
            let has_more = result.page.has_more;
            let next_cursor = match &result.coverage {
                V5Coverage::Incomplete {
                    before: Some(before),
                    ..
                } => Some(before.clone()),
                _ => result.page.older_position(),
            };
            pages.push(result.page);
            if !has_more {
                break;
            }
            cursor = next_cursor;
            assert!(cursor.is_some(), "V5 control page missing cursor");
        }
        pages
    }

    #[test]
    fn v2_d11_ties() {
        let connection = Connection::open_in_memory().expect("open D11 fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        // Reverse source-key order: lexical alpha is key 2 and beta is key 1.
        let alpha_grant = test_grant(&connection, 2, "harness.alpha", Some(SESSION), 1);
        let beta_grant = test_grant(&connection, 1, "harness.beta", Some(SESSION), 2);
        let alpha_owner = owner_for(&connection, &alpha_grant);
        let beta_owner = owner_for(&connection, &beta_grant);
        let owners = vec![alpha_owner.clone(), beta_owner.clone()];

        let per_source = 2_048usize;
        let timestamp = 1_700_000_000_000_000_000u64;
        let watermark = (per_source * 2) as u64;
        let sources: [(&str, &RangeGrantHandle); 2] = [
            ("harness.alpha", &alpha_grant),
            ("harness.beta", &beta_grant),
        ];

        // Insert archive blocks in reverse event order and interleave owners so
        // block_id insertion order opposes the historical time order.
        for chunk in (0..(per_source / 128)).rev() {
            for (source_index, (source, handle)) in sources.iter().enumerate() {
                let mut records = Vec::with_capacity(128);
                for index in (chunk * 128..(chunk + 1) * 128).rev() {
                    let event_id = format!("event-{index:04}");
                    let sequence = (source_index * per_source + index + 1) as u64;
                    let observation = observation_for(
                        source,
                        Some(SESSION),
                        &event_id,
                        0,
                        timestamp,
                        None,
                        None,
                        "equal-time",
                    );
                    records.push(live_input(&observation, sequence));
                }
                write_archive_block(&connection, handle, &records, watermark, timestamp + 10)
                    .expect("write tie archive block");
            }
        }

        let mut a03 = Store::open(":memory:").expect("open A03 oracle");
        let mut cursors: BTreeMap<&str, Option<String>> = BTreeMap::new();
        for (source_index, (source, _handle)) in sources.iter().enumerate() {
            let observations = (0..per_source)
                .map(|index| {
                    observation_for(
                        source,
                        Some(SESSION),
                        &format!("event-{index:04}"),
                        0,
                        timestamp,
                        None,
                        None,
                        "equal-time",
                    )
                })
                .map(|observation| stored_observation(&observation))
                .collect::<Vec<_>>();
            let expected = cursors.get(source).cloned().flatten();
            let next = format!("cursor-{source_index}");
            let batch = ObservationBatch {
                request_id: format!("tie-batch-{source_index}"),
                source_id: (*source).to_owned(),
                expected_cursor: expected,
                next_cursor: next.clone(),
                observations,
            };
            let outcome = a03.commit_batch(&batch).expect("commit A03 tie batch");
            assert_eq!(
                outcome,
                crate::CommitOutcome::Committed {
                    inserted: per_source
                }
            );
            cursors.insert(source, Some(next));
        }

        let d11_snapshot = snapshot(watermark);
        for page_size in [1usize, 7, 64] {
            let oracle_pages = a03_pages(&a03, page_size);
            let run = read_all_pages(
                &connection,
                &owners,
                page_size,
                &d11_snapshot,
                false,
                RangeReadBudgets::sparse(),
            );
            assert_eq!(
                run.pages.len(),
                oracle_pages.len(),
                "D11 page count must match A03 at page size {page_size}"
            );
            assert!(
                run.coverages
                    .iter()
                    .all(|coverage| matches!(coverage, RangeCoverage::Complete)),
                "tie pages must have complete coverage"
            );
            for (page_index, (d11_page, oracle_page)) in
                run.pages.iter().zip(oracle_pages.iter()).enumerate()
            {
                assert_eq!(
                    d11_page.has_more, oracle_page.has_more,
                    "has_more mismatch at page size {page_size} page {page_index}"
                );
                assert_eq!(
                    d11_page.observations, oracle_page.observations,
                    "observation mismatch at page size {page_size} page {page_index}"
                );
            }
            let expected = concatenated_oldest_first(&oracle_pages);
            let actual = concatenated_oldest_first(&run.pages);
            assert_eq!(actual.len(), 4_096);
            assert_eq!(actual, expected);
            // Lexical source order must win over reverse numeric source keys.
            assert_eq!(actual[0].harness_id.as_str(), "harness.alpha");
            assert_eq!(actual[2_048].harness_id.as_str(), "harness.beta");
            assert!(
                run.works
                    .iter()
                    .all(|work| work.locator_work_units <= PINNED_SPARSE_LOCATOR_LIMIT),
                "pinned sparse locator work must hold for tie pages"
            );
        }
    }
    #[derive(Clone)]
    struct D11FixtureRecord {
        sequence: u64,
        source: &'static str,
        event_id: &'static str,
        revision: u32,
        observed_at: u64,
        worker: Option<&'static str>,
        category: Option<&'static str>,
    }

    impl D11FixtureRecord {
        fn input(&self) -> D11RecordInput {
            let observed_at = self.observed_at;
            match self.category {
                Some(category) => live_input(
                    &observation_for(
                        self.source,
                        Some(SESSION),
                        self.event_id,
                        self.revision,
                        observed_at,
                        self.worker,
                        None,
                        category,
                    ),
                    self.sequence,
                ),
                None => D11RecordInput::tombstone(
                    self.event_id,
                    self.revision,
                    observed_at,
                    self.sequence,
                    self.worker,
                    None,
                    None,
                ),
            }
        }

        fn observation(&self) -> Option<Observation> {
            self.category.map(|category| {
                observation_for(
                    self.source,
                    Some(SESSION),
                    self.event_id,
                    self.revision,
                    self.observed_at,
                    self.worker,
                    None,
                    category,
                )
            })
        }
    }

    #[test]
    fn v2_d11_overlap() {
        let connection = Connection::open_in_memory().expect("open D11 fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let alpha_grant = test_grant(&connection, 2, "harness.alpha", Some(SESSION), 1);
        let beta_grant = test_grant(&connection, 1, "harness.beta", Some(SESSION), 2);
        let alpha_owner = owner_for(&connection, &alpha_grant);
        let beta_owner = owner_for(&connection, &beta_grant);
        let owners = vec![alpha_owner.clone(), beta_owner.clone()];

        let records = vec![
            D11FixtureRecord {
                sequence: 1,
                source: "harness.alpha",
                event_id: "e-a1",
                revision: 0,
                observed_at: 100,
                worker: Some("w1"),
                category: Some("alpha-1"),
            },
            D11FixtureRecord {
                sequence: 2,
                source: "harness.alpha",
                event_id: "e-corr",
                revision: 0,
                observed_at: 200,
                worker: Some("w1"),
                category: Some("corr-0"),
            },
            D11FixtureRecord {
                sequence: 3,
                source: "harness.alpha",
                event_id: "e-dead",
                revision: 0,
                observed_at: 300,
                worker: Some("w1"),
                category: Some("dead-0"),
            },
            D11FixtureRecord {
                sequence: 4,
                source: "harness.beta",
                event_id: "e-b1",
                revision: 0,
                observed_at: 100,
                worker: Some("w2"),
                category: Some("beta-1"),
            },
            D11FixtureRecord {
                sequence: 5,
                source: "harness.alpha",
                event_id: "e-a2",
                revision: 0,
                observed_at: 200,
                worker: Some("w2"),
                category: Some("alpha-2"),
            },
            D11FixtureRecord {
                sequence: 6,
                source: "harness.alpha",
                event_id: "e-corr",
                revision: 1,
                observed_at: 150,
                worker: Some("w1"),
                category: Some("corr-1"),
            },
            D11FixtureRecord {
                sequence: 7,
                source: "harness.beta",
                event_id: "e-b2",
                revision: 0,
                observed_at: 200,
                worker: Some("w1"),
                category: Some("beta-2"),
            },
            D11FixtureRecord {
                sequence: 8,
                source: "harness.alpha",
                event_id: "e-dead",
                revision: 1,
                observed_at: 280,
                worker: Some("w1"),
                category: None,
            },
            D11FixtureRecord {
                sequence: 9,
                source: "harness.alpha",
                event_id: "e-hot",
                revision: 0,
                observed_at: 250,
                worker: Some("w1"),
                category: Some("hot-0"),
            },
            D11FixtureRecord {
                sequence: 10,
                source: "harness.alpha",
                event_id: "e-archdead",
                revision: 0,
                observed_at: 220,
                worker: Some("w2"),
                category: Some("archdead-0"),
            },
            D11FixtureRecord {
                sequence: 11,
                source: "harness.alpha",
                event_id: "e-archdead",
                revision: 1,
                observed_at: 240,
                worker: Some("w2"),
                category: None,
            },
            D11FixtureRecord {
                sequence: 12,
                source: "harness.beta",
                event_id: "e-bcorr",
                revision: 0,
                observed_at: 250,
                worker: Some("w2"),
                category: Some("bcorr-0"),
            },
            D11FixtureRecord {
                sequence: 13,
                source: "harness.alpha",
                event_id: "e-a1",
                revision: 1,
                observed_at: 500,
                worker: Some("w1"),
                category: Some("alpha-1-r1"),
            },
            D11FixtureRecord {
                sequence: 14,
                source: "harness.alpha",
                event_id: "e-corr",
                revision: 2,
                observed_at: 700,
                worker: Some("w1"),
                category: Some("corr-2"),
            },
            D11FixtureRecord {
                sequence: 15,
                source: "harness.beta",
                event_id: "e-b1",
                revision: 1,
                observed_at: 600,
                worker: Some("w2"),
                category: Some("beta-1-r1"),
            },
        ];
        let by_sequence = |sequence: u64| {
            records
                .iter()
                .find(|record| record.sequence == sequence)
                .unwrap_or_else(|| panic!("missing sequence {sequence}"))
        };

        // Mixed tiers: sequences 8, 9, 14, 15 stay hot; the rest are written
        // into overlapping blocks in an insertion order unrelated to time.
        for sequence in [8u64, 9, 14, 15] {
            let record = by_sequence(sequence);
            let handle = if record.source == "harness.alpha" {
                &alpha_grant
            } else {
                &beta_grant
            };
            write_hot_record(&connection, handle, &record.input()).expect("write hot record");
        }
        let block_layouts: [(&RangeGrantHandle, &[u64]); 5] = [
            (&beta_grant, &[4, 7]),
            (&alpha_grant, &[2, 10, 11, 13]),
            (&alpha_grant, &[1, 3]),
            (&beta_grant, &[12]),
            (&alpha_grant, &[5, 6]),
        ];
        for (handle, sequences) in block_layouts {
            let inputs = sequences
                .iter()
                .map(|sequence| by_sequence(*sequence).input())
                .collect::<Vec<_>>();
            write_archive_block(&connection, handle, &inputs, 15, 10_000)
                .expect("write overlap archive block");
        }

        let pinned_watermark = 12u64;
        let pinned = snapshot(pinned_watermark);
        let expected_all = {
            let mut rows = records
                .iter()
                .filter(|record| record.sequence <= pinned_watermark)
                .filter_map(D11FixtureRecord::observation)
                .collect::<Vec<_>>();
            rows.sort_by(|left, right| {
                left.observed_at_unix_ns
                    .cmp(&right.observed_at_unix_ns)
                    .then_with(|| {
                        left.harness_id
                            .as_str()
                            .as_bytes()
                            .cmp(right.harness_id.as_str().as_bytes())
                    })
                    .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
                    .then_with(|| left.revision.cmp(&right.revision))
            });
            rows
        };
        let expected_latest = {
            let mut latest: BTreeMap<(&str, &str), &D11FixtureRecord> = BTreeMap::new();
            for record in records
                .iter()
                .filter(|record| record.sequence <= pinned_watermark)
            {
                let key = (record.source, record.event_id);
                latest
                    .entry(key)
                    .and_modify(|current| {
                        if record.revision > current.revision {
                            *current = record;
                        }
                    })
                    .or_insert(record);
            }
            let mut rows = latest
                .into_values()
                .filter(|record| record.sequence <= pinned_watermark)
                .filter_map(D11FixtureRecord::observation)
                .collect::<Vec<_>>();
            rows.sort_by(|left, right| {
                left.observed_at_unix_ns
                    .cmp(&right.observed_at_unix_ns)
                    .then_with(|| {
                        left.harness_id
                            .as_str()
                            .as_bytes()
                            .cmp(right.harness_id.as_str().as_bytes())
                    })
                    .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
                    .then_with(|| left.revision.cmp(&right.revision))
            });
            rows
        };
        assert_eq!(expected_all.len(), 10);
        assert_eq!(expected_latest.len(), 7);
        assert!(
            expected_all
                .iter()
                .all(|row| row.event_id != "e-dead" || row.revision == 0),
            "tombstone revision must not appear in all-revision expected rows"
        );

        for page_size in [1usize, 3, 64] {
            let all_run = read_all_pages(
                &connection,
                &owners,
                page_size,
                &pinned,
                false,
                RangeReadBudgets::sparse(),
            );
            assert!(
                all_run
                    .coverages
                    .iter()
                    .all(|coverage| matches!(coverage, RangeCoverage::Complete))
            );
            let actual = concatenated_oldest_first(&all_run.pages);
            assert_eq!(
                actual, expected_all,
                "all-revision overlap mismatch at page size {page_size}"
            );
            let mut keys = BTreeSet::new();
            for row in &actual {
                assert!(
                    keys.insert((
                        row.harness_id.as_str().to_owned(),
                        row.event_id.clone(),
                        row.revision,
                    )),
                    "duplicate row emitted at page size {page_size}"
                );
            }
            assert!(
                actual.iter().all(|row| row.observed_at_unix_ns < 500),
                "pinned watermark leaked later records"
            );

            let latest_run = read_all_pages(
                &connection,
                &owners,
                page_size,
                &pinned,
                true,
                RangeReadBudgets::sparse(),
            );
            assert!(
                latest_run
                    .coverages
                    .iter()
                    .all(|coverage| matches!(coverage, RangeCoverage::Complete))
            );
            let latest_actual = concatenated_oldest_first(&latest_run.pages);
            assert_eq!(
                latest_actual, expected_latest,
                "latest revision overlap mismatch at page size {page_size}"
            );
            assert!(
                latest_actual.iter().all(|row| {
                    row.event_id != "e-dead"
                        && row.event_id != "e-archdead"
                        && !(row.event_id == "e-corr" && row.revision == 0)
                }),
                "tombstones or superseded revisions leaked into latest-only page"
            );
        }

        // Compare the live all-revision surface with the A03 store oracle.
        let mut a03 = Store::open(":memory:").expect("open A03 oracle");
        for (source, source_index) in [("harness.alpha", 0usize), ("harness.beta", 1usize)] {
            let observations = records
                .iter()
                .filter(|record| {
                    record.source == source
                        && record.sequence <= pinned_watermark
                        && record.category.is_some()
                })
                .filter_map(D11FixtureRecord::observation)
                .map(|observation| stored_observation(&observation))
                .collect::<Vec<_>>();
            let batch = ObservationBatch {
                request_id: format!("overlap-a03-{source_index}"),
                source_id: source.to_owned(),
                expected_cursor: None,
                next_cursor: format!("overlap-cursor-{source_index}"),
                observations,
            };
            a03.commit_batch(&batch).expect("commit A03 overlap batch");
        }
        for page_size in [1usize, 3, 64] {
            let oracle_pages = a03_pages(&a03, page_size);
            let d11_run = read_all_pages(
                &connection,
                &owners,
                page_size,
                &pinned,
                false,
                RangeReadBudgets::sparse(),
            );
            assert_eq!(
                concatenated_oldest_first(&d11_run.pages),
                concatenated_oldest_first(&oracle_pages),
                "A03 overlap equivalence mismatch at page size {page_size}"
            );
        }

        // A later watermark exposes the records written beyond the pinned
        // snapshot without changing the earlier pinned result.
        let later = snapshot(15);
        let later_run = read_all_pages(
            &connection,
            &owners,
            4,
            &later,
            true,
            RangeReadBudgets::sparse(),
        );
        let later_actual = concatenated_oldest_first(&later_run.pages);
        assert!(
            later_actual
                .iter()
                .any(|row| row.event_id == "e-corr" && row.revision == 2),
            "later watermark must observe the hot late correction"
        );
        assert!(
            later_actual
                .iter()
                .all(|row| row.event_id != "e-dead" && row.event_id != "e-archdead"),
            "tombstones still hide their events at the later watermark"
        );
        let replay_run = read_all_pages(
            &connection,
            &owners,
            4,
            &pinned,
            true,
            RangeReadBudgets::sparse(),
        );
        assert_eq!(
            concatenated_oldest_first(&replay_run.pages),
            expected_latest
        );
    }

    #[test]
    fn v2_d11_resume() {
        let fixture = setup_resume_fixture();
        let owners = vec![fixture.alpha_owner.clone()];
        let expected = expected_resume_alpha();
        let pinned = snapshot(11);

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_candidate_keys = 2;
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            3,
            &pinned,
            false,
            budgets,
            "candidate_keys",
        );
        assert_eq!(work.candidate_keys, 2);

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_directory_entries = 2;
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            10,
            &pinned,
            false,
            budgets,
            "directory_entries",
        );
        assert_eq!(work.directory_entries, 2);

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_directory_page = 1;
        let mut query = base_query(&owners, 10, None, budgets);
        query.snapshot_id = Some(pinned.snapshot_id);
        let paged = execute_page(&fixture.connection, &query, &pinned)
            .expect("single-entry directory pages must complete");
        assert!(matches!(paged.coverage, RangeCoverage::Complete));
        assert_eq!(paged.page.observations, expected);
        assert!(paged.work.directory_probes >= 3);
        assert_eq!(paged.work.directory_entries, 3);
        println!(
            "D11_RESUME_DIRECTORY_PAGE page=1 probes={} entries={} rows={} complete=true",
            paged.work.directory_probes,
            paged.work.directory_entries,
            paged.page.observations.len()
        );

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_decoded_records = 2;
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            10,
            &pinned,
            false,
            budgets,
            "decoded_records",
        );
        assert_eq!(work.decoded_records, 1);
        assert_eq!(work.block_reads, 1);

        let uncompressed_c: i64 = fixture
            .connection
            .query_row(
                "SELECT uncompressed_len FROM agenturm_evidence_blocks WHERE block_id = ?1",
                [fixture.block_c],
                |row| row.get(0),
            )
            .expect("read block C metadata");
        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_decoded_bytes =
            usize::try_from(uncompressed_c).expect("positive block bytes fit usize");
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            10,
            &pinned,
            false,
            budgets,
            "decoded_bytes",
        );
        assert_eq!(work.decoded_bytes as i64, uncompressed_c);
        assert_eq!(work.block_reads, 1);

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_block_reads = 1;
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            10,
            &pinned,
            false,
            budgets,
            "block_reads",
        );
        assert_eq!(work.block_reads, 1);

        let mut budgets = RangeReadBudgets::sparse();
        budgets.max_latest_revision_rows = 1;
        let work = interrupt_with_budget(
            &fixture.connection,
            &owners,
            &expected,
            10,
            &pinned,
            true,
            budgets,
            "latest_revision_rows",
        );
        assert!(work.latest_revision_rows > 0);
        assert!(work.latest_revision_probes > 0);

        sweep_partial_resume(
            &fixture.connection,
            &owners,
            &expected,
            3,
            &pinned,
            false,
            "locator_work_units",
            &(1..=120).collect::<Vec<_>>(),
            |budgets, value| budgets.max_locator_work_units = value,
        );
        sweep_partial_resume(
            &fixture.connection,
            &owners,
            &expected,
            3,
            &pinned,
            false,
            "vm_steps",
            &[
                1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1_024, 2_048, 4_096, 8_192, 16_384, 32_768,
                65_536,
            ],
            |budgets, value| budgets.max_vm_steps = u64::try_from(value).expect("small value"),
        );
        sweep_partial_resume(
            &fixture.connection,
            &owners,
            &expected,
            3,
            &pinned,
            false,
            "pager_page_acquisitions",
            &[1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1_024, 2_048, 4_096],
            |budgets, value| {
                budgets.max_pager_page_acquisitions = u64::try_from(value).expect("small value")
            },
        );

        // Unsafe resumes: budgets too small to advance any cursor must deny
        // rather than return a non-progressing continuation.
        let mut query = base_query(&owners, 3, None, {
            let mut budgets = large_budgets();
            budgets.max_locator_work_units = 1;
            budgets
        });
        query.snapshot_id = Some(pinned.snapshot_id);
        assert!(matches!(
            execute_page(&fixture.connection, &query, &pinned),
            Err(D11Error::UnsafeResume(_))
        ));
        let first_before = observation_position(&expected[9], pinned.snapshot_id);
        let mut query_before = base_query(&owners, 3, Some(&first_before), {
            let mut budgets = large_budgets();
            budgets.max_locator_work_units = 1;
            budgets
        });
        query_before.snapshot_id = Some(pinned.snapshot_id);
        assert!(matches!(
            execute_page(&fixture.connection, &query_before, &pinned),
            Err(D11Error::UnsafeResume(_))
        ));

        // Scope leaks across pages: resume the alpha-only source and worker
        // filter with beta authorized alongside, then reject mismatched scopes.
        let both_owners = vec![fixture.alpha_owner.clone(), fixture.beta_owner.clone()];
        let mut scope_budget = large_budgets();
        scope_budget.max_candidate_keys = 2;
        let mut scope_first = base_query(&both_owners, 2, None, scope_budget);
        scope_first.snapshot_id = Some(pinned.snapshot_id);
        scope_first.source_id = Some("harness.alpha");
        scope_first.worker_filter = Some(Some("w1"));
        let first_result =
            execute_page(&fixture.connection, &scope_first, &pinned).expect("first scoped page");
        assert!(matches!(
            first_result.coverage,
            RangeCoverage::Incomplete { .. }
        ));
        let RangeCoverage::Incomplete {
            before: Some(scope_cursor),
            ..
        } = &first_result.coverage
        else {
            panic!("scoped page must carry a cursor");
        };
        let scope_cursor = scope_cursor.clone();
        assert_eq!(scope_cursor.harness_id, "harness.alpha");
        assert_resume_completes(
            &fixture.connection,
            &both_owners,
            &expected,
            2,
            &pinned,
            false,
            Some("harness.alpha"),
            Some(Some("w1")),
            None,
            first_result,
            "scope_resume",
        );

        let mut wrong_source = base_query(&both_owners, 2, Some(&scope_cursor), large_budgets());
        wrong_source.snapshot_id = Some(pinned.snapshot_id);
        wrong_source.source_id = Some("harness.beta");
        assert!(matches!(
            execute_page(&fixture.connection, &wrong_source, &pinned),
            Err(D11Error::Invalid(
                "cursor does not match the query scope or snapshot"
            ))
        ));
        let mut wrong_snapshot_cursor = scope_cursor.clone();
        wrong_snapshot_cursor.snapshot_id = ReadSnapshot::new(10, None);
        let mut wrong_snapshot = base_query(
            &both_owners,
            2,
            Some(&wrong_snapshot_cursor),
            large_budgets(),
        );
        wrong_snapshot.snapshot_id = Some(pinned.snapshot_id);
        assert!(matches!(
            execute_page(&fixture.connection, &wrong_snapshot, &pinned),
            Err(D11Error::Invalid(
                "cursor does not match the query scope or snapshot"
            ))
        ));
        let only_beta = vec![fixture.beta_owner.clone()];
        let mut wrong_owner = base_query(&only_beta, 2, Some(&scope_cursor), large_budgets());
        wrong_owner.snapshot_id = Some(pinned.snapshot_id);
        assert!(matches!(
            execute_page(&fixture.connection, &wrong_owner, &pinned),
            Err(D11Error::Invalid(
                "cursor source is outside the authorized owner scope"
            ))
        ));
        assert!(matches!(
            execute_page(
                &fixture.connection,
                &base_query(&owners, 3, None, large_budgets()),
                &snapshot(13)
            ),
            Err(D11Error::SnapshotNotCovered(_))
        ));

        // Grant revocation between pages fails closed.
        let mut revoke_budget = large_budgets();
        revoke_budget.max_candidate_keys = 2;
        let mut revoke_query = base_query(&owners, 2, None, revoke_budget);
        revoke_query.snapshot_id = Some(pinned.snapshot_id);
        let revoke_first = execute_page(&fixture.connection, &revoke_query, &pinned)
            .expect("first page before revocation");
        let RangeCoverage::Incomplete {
            before: Some(revoke_cursor),
            ..
        } = &revoke_first.coverage
        else {
            panic!("first page before revocation must be incomplete");
        };
        revoke_range_grant(&fixture.connection, &fixture.alpha_grant).expect("revoke alpha grant");
        let mut revoked_resume = base_query(&owners, 2, Some(revoke_cursor), large_budgets());
        revoked_resume.snapshot_id = Some(pinned.snapshot_id);
        assert!(matches!(
            execute_page(&fixture.connection, &revoked_resume, &pinned),
            Err(D11Error::Denied(_))
        ));
        let _ = &fixture.beta_grant;
    }

    #[test]
    fn v2_d11_owners() {
        let connection = Connection::open_in_memory().expect("open D11 owner fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let alpha_grant = test_grant(&connection, 1, "harness.alpha", Some(SESSION), 0);
        let alpha_owner = owner_for(&connection, &alpha_grant);
        let mut owners = vec![alpha_owner.clone()];
        for index in 0..255usize {
            let source = format!("fixture.owner-{index:04}");
            let session = format!("session-{index:04}");
            let handle = test_grant(
                &connection,
                i64::try_from(index + 2).expect("small source key"),
                &source,
                Some(&session),
                u8::try_from(index + 1).expect("255 fits u8"),
            );
            owners.push(owner_for(&connection, &handle));
        }
        assert_eq!(owners.len(), 256);
        let observation = observation_for(
            "harness.alpha",
            Some(SESSION),
            "owner-cap-row",
            0,
            100,
            Some("w1"),
            None,
            "cap",
        );
        write_archive_block(
            &connection,
            &alpha_grant,
            &[D11RecordInput::live(&observation, 1)],
            1,
            1_000,
        )
        .expect("write owner-cap archive block");
        let snapshot = snapshot(1);

        let mut budgets = large_budgets();
        budgets.max_locator_work_units = 20_000;
        let mut query = base_query(&owners, 8, None, budgets.clone());
        query.snapshot_id = Some(snapshot.snapshot_id);
        let accepted = execute_page(&connection, &query, &snapshot)
            .expect("256 authorized owners must be accepted");
        assert!(matches!(accepted.coverage, RangeCoverage::Complete));
        assert_eq!(accepted.page.observations, vec![observation]);
        assert!(accepted.work.revalidation_probes >= 256);
        println!(
            "D11_OWNERS accepted=256 revalidation_probes={} seated_owners={} rows={}",
            accepted.work.revalidation_probes,
            owners.len(),
            accepted.page.observations.len(),
        );

        owners.push(
            EvidenceOwner::new(
                "fixture.owner-0255",
                Some("session-0255".to_owned()),
                "d11-owner-over-cap-domain",
            )
            .expect("valid over-cap owner"),
        );
        assert_eq!(owners.len(), 257);
        let mut refused_query = base_query(&owners, 8, None, budgets);
        refused_query.snapshot_id = Some(snapshot.snapshot_id);
        let refused = execute_page(&connection, &refused_query, &snapshot);
        println!("D11_OWNERS refused=257 error={refused:?}");
        assert!(matches!(
            refused,
            Err(D11Error::Invalid(
                "authorized owner count exceeds its bound"
            ))
        ));
    }

    #[test]
    fn v2_d11_plans() {
        let connection = Connection::open_in_memory().expect("open D11 plan fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let alpha_grant = test_grant(&connection, 2, "harness.alpha", Some(SESSION), 21);
        let alpha_owner = owner_for(&connection, &alpha_grant);
        let auth =
            authenticate_range_grant(&connection, &alpha_grant).expect("authenticate plan owner");
        let make_live = |sequence: u64, event_id: String, time: u64| {
            D11RecordInput::live(
                &observation_for(
                    "harness.alpha",
                    Some(SESSION),
                    &event_id,
                    0,
                    time,
                    Some("w1"),
                    None,
                    &format!("plan-{sequence}"),
                ),
                sequence,
            )
        };
        let first_block: Vec<D11RecordInput> = (1..=8u64)
            .map(|sequence| make_live(sequence, format!("plan-{sequence:02}"), 1_000 + sequence))
            .collect();
        let second_block: Vec<D11RecordInput> = (9..=16u64)
            .map(|sequence| make_live(sequence, format!("plan-{sequence:02}"), 1_000 + sequence))
            .collect();
        write_archive_block(&connection, &alpha_grant, &first_block, 16, 5_000)
            .expect("write first plan block");
        write_archive_block(&connection, &alpha_grant, &second_block, 16, 5_000)
            .expect("write second plan block");
        write_hot_record(
            &connection,
            &alpha_grant,
            &make_live(17, "plan-hot".to_owned(), 2_000),
        )
        .expect("write plan hot row");

        fn explain_plan(connection: &Connection, sql: &str, values: &[Value]) -> Vec<String> {
            let mut statement = connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("prepare explain plan");
            let rows = statement
                .query_map(params_from_iter(values.iter()), |row| {
                    row.get::<_, String>(3)
                })
                .expect("explain plan rows");
            rows.map(|row| row.expect("plan detail")).collect()
        }
        fn assert_search_plan(label: &str, plan: &[String], object: &str, uses_primary: bool) {
            let joined = plan.join(" | ");
            assert!(
                plan.iter().any(|line| line.contains("SEARCH")),
                "{label}: expected an index search, got {joined}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|line| line.trim_start().starts_with("SCAN ")),
                "{label}: full scan is forbidden, got {joined}"
            );
            assert!(
                !joined.contains("USE TEMP B-TREE FOR ORDER BY"),
                "{label}: unbounded temporary ordering is forbidden, got {joined}"
            );
            assert!(
                joined.contains(object),
                "{label}: expected object {object} in {joined}"
            );
            if uses_primary {
                assert!(
                    joined.contains("USING PRIMARY KEY"),
                    "{label}: expected primary-key lookup in {joined}"
                );
            }
        }

        let owner_prefix = vec![
            Value::Integer(auth.source_key),
            Value::Text(alpha_owner.source_id().to_owned()),
            Value::Text(SESSION.to_owned()),
            Value::Text(alpha_owner.access_domain().to_owned()),
            Value::Blob(auth.grant_binding.to_vec()),
        ];
        let mut directory_values = owner_prefix.clone();
        directory_values.push(Value::Integer(16));
        directory_values.push(Value::Integer(8));
        let directory_plan = explain_plan(
            &connection,
            "SELECT block_id FROM d11_directory
             WHERE source_key = ? AND source_id = ? AND session_id IS ?
               AND access_domain = ? AND grant_binding = ?
               AND min_history_sequence <= ?
             ORDER BY high_observed_at_unix_ns DESC, high_event_id COLLATE BINARY DESC,
                      high_revision DESC, block_id DESC
             LIMIT ?",
            &directory_values,
        );
        assert_search_plan(
            "directory_high",
            &directory_plan,
            "d11_directory_owner_high",
            false,
        );

        let mut overlap_values = owner_prefix.clone();
        overlap_values.push(Value::Integer(16));
        overlap_values.push(Value::Integer(1_010));
        overlap_values.push(Value::Integer(1_010));
        overlap_values.push(Value::Integer(8));
        let overlap_plan = explain_plan(
            &connection,
            "SELECT block_id FROM d11_directory
             WHERE source_key = ? AND source_id = ? AND session_id IS ?
               AND access_domain = ? AND grant_binding = ?
               AND min_history_sequence <= ?
               AND low_observed_at_unix_ns < ?
               AND high_observed_at_unix_ns >= ?
             ORDER BY low_observed_at_unix_ns DESC, low_event_id COLLATE BINARY DESC,
                      low_revision DESC, block_id DESC
             LIMIT ?",
            &overlap_values,
        );
        assert_search_plan(
            "directory_overlap",
            &overlap_plan,
            "d11_directory_owner_low",
            false,
        );

        let grant_values = vec![
            Value::Text(alpha_owner.source_id().to_owned()),
            Value::Text(SESSION.to_owned()),
            Value::Text(alpha_owner.access_domain().to_owned()),
        ];
        let grant_plan = explain_plan(
            &connection,
            "SELECT source_key, grant_binding FROM d11_grants
             WHERE source_id = ? AND session_id IS ? AND access_domain = ? AND enabled = 1
             LIMIT 2",
            &grant_values,
        );
        assert_search_plan("grant_resolution", &grant_plan, "d11_grants_owner", false);

        let mut hot_values = owner_prefix.clone();
        hot_values.push(Value::Integer(16));
        let hot_plan = explain_plan(
            &connection,
            "SELECT event_id FROM d11_hot_rows
             WHERE source_key = ? AND source_id = ? AND session_id IS ?
               AND access_domain = ? AND grant_binding = ? AND history_sequence <= ?
             ORDER BY observed_at_unix_ns DESC, event_id COLLATE BINARY DESC, revision DESC
             LIMIT 1",
            &hot_values,
        );
        assert_search_plan("hot_head", &hot_plan, "d11_hot_owner_time", false);

        let latest_plan = explain_plan(
            &connection,
            "SELECT revision, history_sequence FROM d11_revisions
             WHERE source_key = ? AND event_id = ?
             ORDER BY revision DESC LIMIT ?",
            &[
                Value::Integer(auth.source_key),
                Value::Text("plan-01".to_owned()),
                Value::Integer(17),
            ],
        );
        assert_search_plan("latest_revision", &latest_plan, "d11_revisions", true);

        let exact_plan = explain_plan(
            &connection,
            "SELECT record_digest FROM d11_exact_replay
             WHERE grant_binding = ? AND event_id = ? AND revision = ?
               AND source_key = ? AND session_id IS ? AND access_domain = ?",
            &[
                Value::Blob(auth.grant_binding.to_vec()),
                Value::Text("plan-01".to_owned()),
                Value::Integer(0),
                Value::Integer(auth.source_key),
                Value::Text(SESSION.to_owned()),
                Value::Text(auth.access_domain.clone()),
            ],
        );
        assert_search_plan("exact_replay", &exact_plan, "d11_exact_replay", true);

        let meta_plan = explain_plan(
            &connection,
            "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
            &[],
        );
        assert_search_plan("snapshot_coverage", &meta_plan, "d11_meta", true);

        let directory_rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM d11_directory", [], |row| row.get(0))
            .expect("count directory rows");
        let event_rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM d11_exact_replay", [], |row| {
                row.get(0)
            })
            .expect("count event rows");
        let directory_bytes: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat
                 WHERE name IN ('d11_directory', 'd11_directory_owner_high', 'd11_directory_owner_low')",
                [],
                |row| row.get(0),
            )
            .expect("measure directory bytes");
        let total_bytes: i64 = connection
            .query_row("SELECT COALESCE(SUM(pgsize), 0) FROM dbstat", [], |row| {
                row.get(0)
            })
            .expect("measure database bytes");
        assert_eq!(directory_rows, 2);
        assert_eq!(event_rows, 17);
        assert!(directory_rows < event_rows);
        assert!(directory_bytes > 0);
        assert!(directory_bytes < total_bytes);

        let revision_indexes: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_schema
                 WHERE type = 'index' AND tbl_name = 'd11_revisions'",
                [],
                |row| row.get(0),
            )
            .expect("count revision indexes");
        assert_eq!(
            revision_indexes, 0,
            "revisions must not carry a per-event historical time index"
        );
        let mut columns = connection
            .prepare("PRAGMA table_info(d11_revisions)")
            .expect("prepare revision columns");
        let column_names: Vec<String> = columns
            .query_map([], |row| row.get::<_, String>(1))
            .expect("revision columns")
            .map(|row| row.expect("column name"))
            .collect();
        assert!(!column_names.iter().any(|name| name.contains("observed_at")));

        // No production SQL may use an ORDER BY without a bound.
        let source = include_str!("ranges.rs");
        let production = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production source section");
        let mut order_by_count = 0usize;
        let mut remaining = production;
        while let Some(index) = remaining.find("ORDER BY") {
            order_by_count += 1;
            let tail = &remaining[index..];
            let window = &tail[..tail.len().min(500)];
            assert!(
                window.contains("LIMIT"),
                "production ORDER BY is missing a LIMIT bound: {}",
                &window[..window.len().min(120)]
            );
            remaining = &tail[6..];
        }
        assert!(order_by_count >= 4);
        println!(
            "D11_PLANS directory_rows={directory_rows} event_rows={event_rows} directory_bytes={directory_bytes} total_bytes={total_bytes} order_by_bounded={order_by_count} directory_plan={} overlap_plan={} hot_plan={} latest_plan={}",
            directory_plan.join(" | "),
            overlap_plan.join(" | "),
            hot_plan.join(" | "),
            latest_plan.join(" | "),
        );
    }

    #[test]
    fn v2_d11_cost_and_v5_control() {
        let d11 = setup_d11_cost_fixture();
        let v5 = setup_v5_control_fixture();
        let d11_owners = vec![d11.owner.clone()];
        let v5_owners = vec![v5.owner.clone()];
        let pinned_snapshot = snapshot(256);

        let mut oracle = Store::open(":memory:").expect("open A03 oracle");
        let oracle_observations: Vec<StoredObservation> = (0..256usize)
            .map(|index| {
                let event_id = format!("control-event-{index:04}");
                let worker = if index % 64 == 0 { WORKER_B } else { WORKER_A };
                stored_observation(&observation_for(
                    "harness.alpha",
                    Some(SESSION),
                    &event_id,
                    0,
                    10_000 - index as u64,
                    Some(worker),
                    Some(TURN_A),
                    &event_id,
                ))
            })
            .collect();
        oracle
            .commit_batch(&ObservationBatch {
                request_id: "control-batch".to_owned(),
                source_id: "harness.alpha".to_owned(),
                expected_cursor: None,
                next_cursor: "control-cursor".to_owned(),
                observations: oracle_observations,
            })
            .expect("commit A03 cost workload");
        let expected_continuous = concatenated_oldest_first(&a03_pages(&oracle, 16));
        let expected_sparse: Vec<Observation> = expected_continuous
            .iter()
            .filter(|observation| observation.identity.worker_id.as_deref() == Some(WORKER_B))
            .cloned()
            .collect();
        assert_eq!(expected_continuous.len(), 256);
        assert_eq!(expected_sparse.len(), 4);

        type CostCase<'a> = (
            &'a str,
            Option<Option<&'a str>>,
            usize,
            u64,
            &'a Vec<Observation>,
        );
        let cases: [CostCase<'_>; 2] = [
            (
                "sparse",
                Some(Some(WORKER_B)),
                PINNED_SPARSE_LOCATOR_LIMIT,
                PINNED_SPARSE_PAGER_LIMIT,
                &expected_sparse,
            ),
            (
                "continuous",
                None,
                PINNED_CONTINUOUS_LOCATOR_LIMIT,
                PINNED_CONTINUOUS_PAGER_LIMIT,
                &expected_continuous,
            ),
        ];
        for (label, worker_filter, locator_ceiling, pager_ceiling, expected) in cases {
            let d11_budget = if label == "sparse" {
                RangeReadBudgets::sparse()
            } else {
                RangeReadBudgets::continuous()
            };
            assert_eq!(d11_budget.max_locator_work_units, locator_ceiling);
            assert_eq!(d11_budget.max_vm_steps, PINNED_CONTINUOUS_VM_STEPS);
            assert_eq!(d11_budget.max_pager_page_acquisitions, pager_ceiling);
            let mut d11_query = base_query(&d11_owners, 16, None, d11_budget.clone());
            d11_query.snapshot_id = Some(pinned_snapshot.snapshot_id);
            d11_query.latest_revision_only = true;
            d11_query.worker_filter = worker_filter;
            let first = execute_page(&d11.connection, &d11_query, &pinned_snapshot)
                .unwrap_or_else(|error| panic!("D11 {label} pinned page failed: {error:?}"));
            assert!(
                matches!(first.coverage, RangeCoverage::Complete),
                "D11 {label} pinned page must complete"
            );
            assert!(first.work.locator_work_units > 0);
            assert!(first.work.locator_work_units <= locator_ceiling);
            assert!(first.work.sqlite_vm_steps > 0);
            assert!(first.work.sqlite_vm_steps <= PINNED_CONTINUOUS_VM_STEPS);
            assert!(first.work.pager_page_acquisitions > 0);
            assert!(first.work.pager_page_acquisitions <= pager_ceiling);
            assert_eq!(first.work.pager_page_acquisition_overshoot, 0);
            assert!(first.work.decoded_records <= d11_budget.max_decoded_records);
            assert!(first.work.decoded_bytes <= d11_budget.max_decoded_bytes);
            assert!(first.work.block_reads <= d11_budget.max_block_reads);
            assert_eq!(
                first.work.locator_work_units,
                first.work.directory_probes
                    + first.work.directory_entries
                    + first.work.overlap_probes
                    + first.work.overlap_entries
                    + first.work.hot_probes
                    + first.work.hot_rows
                    + first.work.block_metadata_probes
                    + first.work.block_head_entries
                    + first.work.latest_revision_probes
                    + first.work.latest_revision_rows
                    + first.work.revalidation_probes
            );

            let expected_first = if expected.len() <= 16 {
                expected.clone()
            } else {
                expected[expected.len() - 16..].to_vec()
            };
            assert_eq!(first.page.observations, expected_first);
            assert_eq!(first.page.has_more, expected.len() > 16);

            let v5_budget =
                v5_read_budgets(locator_ceiling, PINNED_CONTINUOUS_VM_STEPS, pager_ceiling);
            let v5_query = v5_query(&v5_owners, 16, None, worker_filter, true, v5_budget);
            let v5_first = v5_page(&v5.connection, &v5_query, 256)
                .unwrap_or_else(|error| panic!("V5 {label} pinned page failed: {error}"));
            assert!(matches!(v5_first.coverage, V5Coverage::Complete));
            assert_eq!(v5_first.page.observations, first.page.observations);
            assert!(v5_first.work.locator_work_units > 0);
            assert!(v5_first.work.locator_work_units <= locator_ceiling);
            assert!(v5_first.work.sqlite_vm_steps > 0);
            assert!(v5_first.work.sqlite_vm_steps <= PINNED_CONTINUOUS_VM_STEPS);
            assert!(v5_first.work.pager_page_acquisitions > 0);
            assert!(v5_first.work.pager_page_acquisitions <= pager_ceiling);
            assert_eq!(v5_first.work.pager_page_acquisition_overshoot, 0);
            assert_eq!(
                v5_first.work.locator_work_units,
                v5_first.work.locator_visits
                    + v5_first.work.latest_revision_probes
                    + v5_first.work.revalidation_probes
            );
            println!(
                "D11_COST_READ approval=owner-approval-2026-12-22 engine=d11 label={label} limit=16 locator_units={} locator_ceiling={locator_ceiling} vm_steps={} vm_ceiling={PINNED_CONTINUOUS_VM_STEPS} pager={} pager_ceiling={pager_ceiling} overshoot={} decoded_records={} decoded_bytes={} block_reads={} rows={} complete=true",
                first.work.locator_work_units,
                first.work.sqlite_vm_steps,
                first.work.pager_page_acquisitions,
                first.work.pager_page_acquisition_overshoot,
                first.work.decoded_records,
                first.work.decoded_bytes,
                first.work.block_reads,
                first.page.observations.len(),
            );
            println!(
                "D11_COST_READ approval=owner-approval-2026-12-22 engine=v5_control label={label} limit=16 locator_units={} locator_visits={} latest_probes={} revalidation_probes={} locator_ceiling={locator_ceiling} vm_steps={} vm_ceiling={PINNED_CONTINUOUS_VM_STEPS} pager={} pager_ceiling={pager_ceiling} overshoot={} decoded_records={} decoded_bytes={} block_reads={} rows={} complete=true",
                v5_first.work.locator_work_units,
                v5_first.work.locator_visits,
                v5_first.work.latest_revision_probes,
                v5_first.work.revalidation_probes,
                v5_first.work.sqlite_vm_steps,
                v5_first.work.pager_page_acquisitions,
                v5_first.work.pager_page_acquisition_overshoot,
                v5_first.work.decoded_records,
                v5_first.work.decoded_bytes,
                v5_first.work.block_reads,
                v5_first.page.observations.len(),
            );

            // Concatenated paged reads must match A03 and the frozen V5 control.
            let d11_pages = read_all_pages_filtered(
                &d11.connection,
                &d11_owners,
                16,
                &pinned_snapshot,
                true,
                worker_filter,
                large_budgets(),
            );
            let d11_concatenated = concatenated_oldest_first(&d11_pages);
            assert_eq!(&d11_concatenated, expected);
            let v5_pages = v5_read_all_pages(&v5.connection, &v5_owners, 16, 256, worker_filter);
            let v5_concatenated = concatenated_oldest_first(&v5_pages);
            assert_eq!(&v5_concatenated, expected);
            assert_eq!(d11_concatenated.len(), v5_concatenated.len());
            assert_eq!(d11_pages.len(), v5_pages.len());
        }

        let d11_directory_rows: i64 = d11
            .connection
            .query_row("SELECT COUNT(*) FROM d11_directory", [], |row| row.get(0))
            .expect("count D11 directory rows");
        let d11_directory_bytes = dbstat_named_bytes(
            &d11.connection,
            &[
                "d11_directory",
                "d11_directory_owner_high",
                "d11_directory_owner_low",
            ],
        );
        let d11_event_metadata_bytes = dbstat_named_bytes(
            &d11.connection,
            &[
                "d11_revisions",
                "d11_exact_replay",
                "d11_hot_rows",
                "d11_hot_owner_time",
            ],
        );
        let d11_evidence_bytes = dbstat_named_bytes(
            &d11.connection,
            &[
                "agenturm_evidence_blocks",
                "agenturm_evidence_blocks_by_owner",
            ],
        );
        let d11_total_bytes = dbstat_total_bytes(&d11.connection);

        let v5_locator_rows: i64 = v5
            .connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_v4_observation_locators",
                [],
                |row| row.get(0),
            )
            .expect("count V5 locator rows");
        let v5_locator_bytes = dbstat_named_bytes(
            &v5.connection,
            &[
                "agenturm_v4_observation_locators",
                "agenturm_v5_active_locators_by_owner_time",
            ],
        );
        let v5_evidence_bytes = dbstat_named_bytes(
            &v5.connection,
            &[
                "agenturm_evidence_blocks",
                "agenturm_evidence_blocks_by_owner",
            ],
        );
        let v5_total_bytes = dbstat_total_bytes(&v5.connection);
        assert_eq!(d11_directory_rows, 2);
        assert_eq!(v5_locator_rows, 256);
        assert!(d11_directory_rows < v5_locator_rows);
        assert!(d11_directory_bytes > 0);
        assert!(v5_locator_bytes > 0);
        assert!(d11_evidence_bytes > 0);
        assert!(v5_evidence_bytes > 0);
        assert!(d11_total_bytes > 0);
        assert!(v5_total_bytes > 0);
        println!(
            "D11_COST_STORAGE approval=owner-approval-2026-12-22 event_count=256 block_count=2 d11_directory_rows={d11_directory_rows} d11_directory_bytes={d11_directory_bytes} d11_event_metadata_bytes={d11_event_metadata_bytes} d11_evidence_bytes={d11_evidence_bytes} d11_total_bytes={d11_total_bytes} v5_locator_rows={v5_locator_rows} v5_locator_bytes={v5_locator_bytes} v5_evidence_bytes={v5_evidence_bytes} v5_total_bytes={v5_total_bytes}",
        );
        let _ = &d11.grant;
    }

    #[test]
    fn v2_d11_coverage_contiguous_and_archive_atomic() {
        let connection = Connection::open_in_memory().expect("open D11 coverage fixture");
        initialize_d11_schema(&connection).expect("install D11 schema");
        let grant = test_grant(&connection, 1, "harness.alpha", Some(SESSION), 51);
        let owner = owner_for(&connection, &grant);
        let owners = [owner];
        let record = |sequence: u64, event_id: &str, observed_at: u64| {
            let observation = observation_for(
                "harness.alpha",
                Some(SESSION),
                event_id,
                0,
                observed_at,
                Some("w1"),
                None,
                event_id,
            );
            D11RecordInput::live(&observation, sequence)
        };

        // A later sequence written first cannot publish coverage past the gap.
        write_archive_block(&connection, &grant, &[record(2, "cov-e2", 200)], 2, 1_000)
            .expect("write out-of-order archive block");
        let coverage: i64 = connection
            .query_row(
                "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("read coverage watermark");
        assert_eq!(coverage, 0);
        let snapshot_two = snapshot(2);
        let mut gap_query = base_query(&owners, 10, None, large_budgets());
        gap_query.snapshot_id = Some(snapshot_two.snapshot_id);
        assert!(matches!(
            execute_page(&connection, &gap_query, &snapshot_two),
            Err(D11Error::SnapshotNotCovered(_))
        ));

        // Filling the missing prefix publishes only the contiguous coverage.
        write_archive_block(&connection, &grant, &[record(1, "cov-e1", 100)], 2, 1_001)
            .expect("write earlier archive block");
        let coverage: i64 = connection
            .query_row(
                "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("read contiguous coverage watermark");
        assert_eq!(coverage, 2);
        let complete =
            execute_page(&connection, &gap_query, &snapshot_two).expect("read contiguous snapshot");
        assert!(matches!(complete.coverage, RangeCoverage::Complete));
        assert!(!complete.page.has_more);
        assert_eq!(complete.page.observations.len(), 2);

        // A failed archive transaction rolls back its block, directory and
        // exact rows without advancing coverage.
        let failed = write_archive_block(
            &connection,
            &grant,
            &[record(3, "cov-e3", 300), record(4, "cov-e1", 400)],
            4,
            1_002,
        );
        assert!(failed.is_err());
        let coverage: i64 = connection
            .query_row(
                "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("read coverage after failed write");
        assert_eq!(coverage, 2);
        for (table, expected) in [
            ("d11_directory", 2i64),
            ("d11_exact_replay", 2),
            ("agenturm_evidence_blocks", 2),
        ] {
            let count: i64 = connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("count rolled-back archive rows");
            assert_eq!(count, expected, "{table} retained failed archive rows");
        }

        write_hot_record(&connection, &grant, &record(3, "cov-e3", 300))
            .expect("write contiguous hot row");
        let coverage: i64 = connection
            .query_row(
                "SELECT coverage_watermark FROM d11_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("read hot-advanced coverage watermark");
        assert_eq!(coverage, 3);
        let snapshot_three = snapshot(3);
        let mut final_query = base_query(&owners, 10, None, large_budgets());
        final_query.snapshot_id = Some(snapshot_three.snapshot_id);
        let final_page = execute_page(&connection, &final_query, &snapshot_three)
            .expect("read hot-advanced snapshot");
        assert!(matches!(final_page.coverage, RangeCoverage::Complete));
        assert_eq!(final_page.page.observations.len(), 3);
    }

    #[test]
    fn v2_d11_limits_and_controls() {
        // Pager acquisitions are measured with SQLite's progress callback,
        // whose sampling is approximate: a tight budget can overshoot. The
        // pinned ceiling is a measured ceiling, not a strict runtime bound.
        let limits = setup_resume_fixture();
        let limit_owners = vec![limits.alpha_owner.clone()];
        let limit_snapshot = snapshot(11);
        let mut pager_overshoot_observed = 0u64;
        let mut pager_partial_pages = 0usize;
        let mut pager_unsafe_denied = 0usize;
        for budget in [1usize, 2, 4, 8, 16, 32, 64] {
            let mut budgets = RangeReadBudgets::sparse();
            budgets.max_pager_page_acquisitions = u64::try_from(budget).expect("small budget");
            let mut query = base_query(&limit_owners, 3, None, budgets);
            query.snapshot_id = Some(limit_snapshot.snapshot_id);
            match execute_page(&limits.connection, &query, &limit_snapshot) {
                Err(D11Error::UnsafeResume(_)) => pager_unsafe_denied += 1,
                Err(error) => panic!("pager budget {budget} failed unexpectedly: {error:?}"),
                Ok(result) => {
                    if result.page.has_more && !result.page.observations.is_empty() {
                        pager_partial_pages += 1;
                    }
                    if result.work.pager_page_acquisition_overshoot > 0 {
                        pager_overshoot_observed = pager_overshoot_observed
                            .max(result.work.pager_page_acquisition_overshoot);
                        println!(
                            "D11_PAGER_STRICT budget={budget} measured={} overshoot={} rows={} incomplete={} strict_runtime_bound=false",
                            result.work.pager_page_acquisitions,
                            result.work.pager_page_acquisition_overshoot,
                            result.page.observations.len(),
                            matches!(result.coverage, RangeCoverage::Incomplete { .. }),
                        );
                    }
                }
            }
        }
        assert!(pager_partial_pages > 0);
        assert!(
            pager_overshoot_observed > 0,
            "pager progress sampling must expose overshoot at a tight budget"
        );
        assert!(pager_unsafe_denied > 0);

        // Decode-memory accounting is a measured per-block peak only; this is
        // not an allocator/retained-heap proof.
        let cost = setup_d11_cost_fixture();
        let cost_owners = vec![cost.owner.clone()];
        let cost_snapshot = snapshot(256);
        let mut continuous_budget = RangeReadBudgets::continuous();
        continuous_budget.max_locator_work_units = PINNED_CONTINUOUS_LOCATOR_LIMIT;
        continuous_budget.max_vm_steps = PINNED_CONTINUOUS_VM_STEPS;
        continuous_budget.max_pager_page_acquisitions = PINNED_CONTINUOUS_PAGER_LIMIT;
        let mut cost_query = base_query(&cost_owners, 16, None, continuous_budget);
        cost_query.snapshot_id = Some(cost_snapshot.snapshot_id);
        cost_query.latest_revision_only = true;
        let measured = execute_page(&cost.connection, &cost_query, &cost_snapshot)
            .expect("pinned continuous read");
        assert!(matches!(measured.coverage, RangeCoverage::Complete));
        assert_eq!(measured.work.pager_page_acquisition_overshoot, 0);
        assert!(measured.work.pager_page_acquisitions <= PINNED_CONTINUOUS_PAGER_LIMIT);
        assert!(measured.work.max_decoded_block_frame_bytes > 0);
        assert!(measured.work.max_decoded_block_uncompressed_bytes > 0);
        assert!(
            measured.work.max_decoded_block_frame_bytes
                <= crate::evidence_codec::MAX_BLOCK_FRAME_BYTES
        );
        assert!(
            measured.work.max_decoded_block_uncompressed_bytes
                <= crate::evidence_codec::MAX_BLOCK_UNCOMPRESSED_BYTES
        );
        println!(
            "D11_DECODE_MEMORY proof=measured_per_block_only allocator_retained_proof=absent max_block_frame_bytes={} max_block_uncompressed_bytes={} decoded_records={} decoded_bytes={} block_reads={} frame_ceiling={} uncompressed_ceiling={}",
            measured.work.max_decoded_block_frame_bytes,
            measured.work.max_decoded_block_uncompressed_bytes,
            measured.work.decoded_records,
            measured.work.decoded_bytes,
            measured.work.block_reads,
            crate::evidence_codec::MAX_BLOCK_FRAME_BYTES,
            crate::evidence_codec::MAX_BLOCK_UNCOMPRESSED_BYTES,
        );

        // Overlap fan-out refusal happens before decoding any overlapping
        // block when the bounded fan-out would be exceeded.
        let overlap_connection =
            Connection::open_in_memory().expect("open overlap fan-out fixture");
        initialize_d11_schema(&overlap_connection).expect("install overlap fan-out schema");
        let overlap_grant = test_grant(&overlap_connection, 3, "harness.alpha", Some(SESSION), 41);
        let overlap_owner = owner_for(&overlap_connection, &overlap_grant);
        for block_index in 0..4usize {
            let low = observation_for(
                "harness.alpha",
                Some(SESSION),
                &format!("low-{block_index}"),
                0,
                100,
                Some("w1"),
                None,
                "low",
            );
            let high = observation_for(
                "harness.alpha",
                Some(SESSION),
                &format!("high-{block_index}"),
                0,
                200,
                Some("w1"),
                None,
                "high",
            );
            write_archive_block(
                &overlap_connection,
                &overlap_grant,
                &[
                    D11RecordInput::live(&low, block_index as u64 * 2 + 1),
                    D11RecordInput::live(&high, block_index as u64 * 2 + 2),
                ],
                8,
                1_000,
            )
            .expect("write overlapping block");
        }
        let overlap_snapshot = snapshot(8);
        let inside_overlap = ObservationPosition {
            observed_at_unix_ns: 150,
            harness_id: "harness.alpha".to_owned(),
            event_id: "m".to_owned(),
            revision: 0,
            snapshot_id: overlap_snapshot.snapshot_id,
        };
        let mut fanout_budget = RangeReadBudgets::sparse();
        fanout_budget.max_overlap_blocks = 2;
        let overlap_owners = [overlap_owner.clone()];
        let mut fanout_query =
            base_query(&overlap_owners, 10, Some(&inside_overlap), fanout_budget);
        fanout_query.snapshot_id = Some(overlap_snapshot.snapshot_id);
        let fanout_refused = execute_page(&overlap_connection, &fanout_query, &overlap_snapshot);
        println!("D11_CONTROLS overlap_fanout={fanout_refused:?}");
        assert!(matches!(
            fanout_refused,
            Err(D11Error::OverlapFanoutExceeded { limit: 2 })
        ));
        let mut zero_overlap_budget = RangeReadBudgets::sparse();
        zero_overlap_budget.max_overlap_blocks = 0;
        let mut zero_overlap_query = base_query(&overlap_owners, 10, None, zero_overlap_budget);
        zero_overlap_query.snapshot_id = Some(overlap_snapshot.snapshot_id);
        assert!(matches!(
            execute_page(&overlap_connection, &zero_overlap_query, &overlap_snapshot),
            Err(D11Error::Invalid("D11 read budget is zero or absent"))
        ));

        // A corrupted sparse boundary must fail closed rather than emit an
        // incompletely bounded page.
        let corrupt = setup_resume_fixture();
        corrupt
            .connection
            .execute(
                "UPDATE d11_directory SET high_event_id = 'e99' WHERE block_id = ?1",
                [corrupt.block_c],
            )
            .expect("corrupt directory high boundary");
        let corrupt_owners = [corrupt.alpha_owner.clone()];
        let corrupt_snapshot = snapshot(11);
        let mut corrupt_query = base_query(&corrupt_owners, 10, None, large_budgets());
        corrupt_query.snapshot_id = Some(corrupt_snapshot.snapshot_id);
        let corrupt_result = execute_page(&corrupt.connection, &corrupt_query, &corrupt_snapshot);
        println!("D11_CONTROLS corrupt_boundary={corrupt_result:?}");
        assert!(matches!(corrupt_result, Err(D11Error::Corrupt(_))));

        // Exactly exhausting the candidate-key budget is complete; declaring
        // incomplete requires one more candidate to exist beyond the budget.
        let boundary = setup_resume_fixture();
        let boundary_owners = [boundary.alpha_owner.clone()];
        let boundary_snapshot = snapshot(11);
        let mut boundary_budgets = large_budgets();
        boundary_budgets.max_candidate_keys = 10;
        let mut boundary_query = base_query(&boundary_owners, 10, None, boundary_budgets);
        boundary_query.snapshot_id = Some(boundary_snapshot.snapshot_id);
        let boundary_result =
            execute_page(&boundary.connection, &boundary_query, &boundary_snapshot)
                .expect("exact candidate-key exhaustion must complete");
        assert!(matches!(boundary_result.coverage, RangeCoverage::Complete));
        assert!(!boundary_result.page.has_more);
        assert_eq!(boundary_result.page.observations.len(), 10);
        assert_eq!(boundary_result.work.candidate_keys, 10);

        let mut short_budgets = large_budgets();
        short_budgets.max_candidate_keys = 9;
        let mut short_query = base_query(&boundary_owners, 10, None, short_budgets);
        short_query.snapshot_id = Some(boundary_snapshot.snapshot_id);
        let short_result = execute_page(&boundary.connection, &short_query, &boundary_snapshot)
            .expect("short candidate budget returns an incomplete page");
        assert!(matches!(
            short_result.coverage,
            RangeCoverage::Incomplete { .. }
        ));
        assert!(short_result.page.has_more);
        assert!(!short_result.page.observations.is_empty());
        assert!(short_result.page.observations.len() < 10);

        // Exact replay lookup is keyed separately from historical time
        // navigation and can read a future correction or a hot tombstone.
        let exact = setup_resume_fixture();
        let extra_grant = |session: Option<&str>, tag: u8| {
            let scope = ContentGrantScope::new(
                ExtensionId::parse("harness.alpha".to_owned()).expect("valid wrong-owner source"),
                ContentKind::CodexEditDetail,
                [tag; 32],
            );
            persist_range_grant(
                &exact.connection,
                &scope,
                session.map(str::to_owned),
                1,
                [tag; 16],
            )
            .expect("persist wrong-owner range grant")
        };
        let wrong_session_grant = extra_grant(Some("session-b"), 11);
        let wrong_domain_grant = extra_grant(Some(SESSION), 12);
        let transaction = exact
            .connection
            .unchecked_transaction()
            .expect("begin exact replay check");
        let archived = exact_replay_lookup(&transaction, &exact.alpha_grant, "e05", 0)
            .expect("exact archive replay lookup")
            .expect("archived e05 exists");
        match archived {
            ExactReplayRecord::Live(observation) => {
                assert_eq!(observation.event_id, "e05");
                assert_eq!(observation.revision, 0);
                assert_eq!(observation.observed_at_unix_ns, 500);
            }
            other => panic!("expected live archived replay, got {other:?}"),
        }
        let future = exact_replay_lookup(&transaction, &exact.alpha_grant, "e05", 1)
            .expect("exact future replay lookup")
            .expect("future correction exists");
        match future {
            ExactReplayRecord::Live(observation) => {
                assert_eq!(observation.revision, 1);
                assert_eq!(observation.observed_at_unix_ns, 550);
            }
            other => panic!("expected live future correction, got {other:?}"),
        }
        let hot = exact_replay_lookup(&transaction, &exact.alpha_grant, "e08", 0)
            .expect("exact hot replay lookup")
            .expect("hot e08 exists");
        assert!(matches!(hot, ExactReplayRecord::Live(_)));
        assert!(
            exact_replay_lookup(&transaction, &exact.alpha_grant, "missing", 0)
                .expect("missing exact replay lookup")
                .is_none()
        );
        assert!(matches!(
            exact_replay_lookup_with_vm_limit(&transaction, &exact.alpha_grant, "e05", 0, 1),
            Err(D11Error::BudgetIncomplete)
        ));
        for wrong_grant in [&wrong_session_grant, &wrong_domain_grant] {
            for (event_id, revision) in [("e05", 0), ("e08", 0)] {
                assert!(
                    exact_replay_lookup(&transaction, wrong_grant, event_id, revision)
                        .expect("wrong-owner exact lookup")
                        .is_none(),
                    "wrong-owner exact lookup leaked {event_id} revision {revision}"
                );
            }
        }
        transaction.commit().expect("commit exact replay read");
        write_hot_record(
            &exact.connection,
            &exact.alpha_grant,
            &D11RecordInput::tombstone("e-tomb", 0, 1_100, 13, Some("w1"), None, None),
        )
        .expect("write exact tombstone");
        let transaction = exact
            .connection
            .unchecked_transaction()
            .expect("begin exact tombstone check");
        let tombstone = exact_replay_lookup(&transaction, &exact.alpha_grant, "e-tomb", 0)
            .expect("exact tombstone lookup")
            .expect("tombstone exists");
        assert!(matches!(tombstone, ExactReplayRecord::Tombstone));
        for wrong_grant in [&wrong_session_grant, &wrong_domain_grant] {
            assert!(
                exact_replay_lookup(&transaction, wrong_grant, "e-tomb", 0)
                    .expect("wrong-owner tombstone lookup")
                    .is_none()
            );
        }
        transaction.commit().expect("commit exact tombstone read");
        exact
            .connection
            .execute(
                "UPDATE d11_exact_replay
                 SET state = 'retired', block_id = NULL, record_ordinal = NULL,
                     record_digest = NULL
                 WHERE source_key = 2 AND event_id = 'e07' AND revision = 0",
                [],
            )
            .expect("retire archived exact replay row");
        let transaction = exact
            .connection
            .unchecked_transaction()
            .expect("begin exact retired check");
        let retired = exact_replay_lookup(&transaction, &exact.alpha_grant, "e07", 0)
            .expect("exact retired replay lookup")
            .expect("retired e07 exists");
        assert!(matches!(retired, ExactReplayRecord::Retired));
        for wrong_grant in [&wrong_session_grant, &wrong_domain_grant] {
            assert!(
                exact_replay_lookup(&transaction, wrong_grant, "e07", 0)
                    .expect("wrong-owner retired lookup")
                    .is_none(),
                "wrong-owner exact lookup leaked retired state"
            );
        }
        transaction.commit().expect("commit exact retired read");
        let replay_columns: Vec<String> = exact
            .connection
            .prepare("PRAGMA table_info(d11_exact_replay)")
            .expect("prepare exact columns")
            .query_map([], |row| row.get::<_, String>(1))
            .expect("read exact columns")
            .map(|row| row.expect("column name"))
            .collect();
        assert!(
            !replay_columns
                .iter()
                .any(|name| name.contains("observed_at"))
        );
        for owner_column in ["session_id", "access_domain", "grant_binding"] {
            assert!(
                replay_columns.iter().any(|name| name == owner_column),
                "d11_exact_replay is missing owner binding column {owner_column}"
            );
        }

        println!(
            "D11_CONTROLS expected_failures=overlap_fanout:1,corrupt_boundary:1,zero_budget:1,pager_unsafe:{pager_unsafe_denied},exact_replay:4 exact_replay_time_columns=0 passing_controls=3"
        );
    }
}
