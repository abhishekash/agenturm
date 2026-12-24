//! Test-only D14 research archive candidate: D10 external-locator compact blocks
//! composed with a sparse owner/time block directory and supported lifecycle.
//!
//! This module intentionally is not production-wired. It does not alter V4/V5
//! schemas, migrations, permissions or format selection. It implements the
//! research candidate lifecycle (transactional admission, compact block
//! encoding, exact replay and bounded reads) on isolated synthetic SQLite
//! databases only.

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Display, Formatter};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationPage, ObservationPosition,
    ObservationScope, ReadSnapshot,
};
use agenturm_sqlite_metrics::{
    PagerPageScope, PagerProgressGuard, StatementVmBudget, StatementVmScope,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::archive_lab::{
    self, Arm, AuthenticatedGrant, BoundedEncodeOutcome, CompactEntry, D10Error,
    DecodedCompactBlock, GrantHandle, GrantKind,
};
use crate::archive_lab_ranges::{
    D11Error, MAX_AUTHORIZED_OWNERS, RangeCoverage, RangeHistoryQuery, RangeHistoryResult,
    RangeReadBudgets, RangeSnapshot, RangeWork,
};
use crate::content_grant::{ContentGrantScope, ContentKind, MetadataGrantKind, MetadataGrantScope};
use crate::evidence_blocks::EvidenceOwner;
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::evidence_locator::{LocatorState, ObservationLocator};
use crate::telemetry_payload::{
    Admission as TelemetryAdmission, TelemetryBinding, TelemetryPayload, TelemetryPayloadRecord,
};
use crate::v2_receipts::{AdmissionOutcome, HistorySequence};
use crate::{ObservationBatch, ObservationKind, StoredObservation, StoredScope};

const CANDIDATE_SCHEMA_VERSION: i64 = 1403;
const COMPACT_ARCHIVED_AT_UNIX_NS: u64 = 1_700_000_001_000_000_000;
const DIR_CURSOR_PAGE: i64 = 1;
const HOT_QUERY_PAGE: i64 = 8;
pub(crate) const MAX_TELEMETRY_PAYLOAD_FRAME_BYTES: usize = 32_768;
pub(crate) const MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES: usize = 24_576;
const TELEMETRY_PAYLOAD_FRAME_DIGEST_DOMAIN: &[u8] = b"agenturm-telemetry-payload-frame/1\0";

/// Test-only process-kill or pause checkpoint used by D08R proofs. The hook is
/// inert unless the test process sets AGENTURM_V2_D08R_FAULT_POINT and
/// AGENTURM_V2_D08R_FAULT_MARKER; when active it writes the marker and pauses
/// so the parent test can SIGKILL the process, or resume it by creating
/// `{AGENTURM_V2_D08R_FAULT_RELEASE}.{point}.release` when the release env var
/// is set.
pub(crate) fn d08r_fault_point(point: &str) {
    let Ok(expected) = std::env::var("AGENTURM_V2_D08R_FAULT_POINT") else {
        return;
    };
    if expected != point {
        return;
    }
    let marker = std::env::var("AGENTURM_V2_D08R_FAULT_MARKER")
        .expect("AGENTURM_V2_D08R_FAULT_MARKER is required for a fault point");
    std::fs::write(format!("{marker}.{point}"), b"paused").expect("write D08R fault marker");
    if let Ok(release_base) = std::env::var("AGENTURM_V2_D08R_FAULT_RELEASE") {
        let release = format!("{release_base}.{point}.release");
        while !std::path::Path::new(&release).exists() {
            std::thread::sleep(Duration::from_millis(25));
        }
        return;
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

const COMMON_SCHEMA: &str = r#"
CREATE TABLE d10_sources (
    source_key INTEGER NOT NULL PRIMARY KEY CHECK(typeof(source_key) = 'integer' AND source_key > 0),
    source_id TEXT NOT NULL UNIQUE COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96)
) WITHOUT ROWID;

CREATE TABLE d10_batches (
    sequence INTEGER NOT NULL PRIMARY KEY CHECK(typeof(sequence) = 'integer' AND sequence > 0),
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    next_cursor TEXT NOT NULL COLLATE BINARY CHECK(length(CAST(next_cursor AS BLOB)) >= 1),
    UNIQUE(source_key, sequence)
) WITHOUT ROWID;

CREATE TABLE d10_grants (
    access_domain TEXT NOT NULL PRIMARY KEY COLLATE BINARY
        CHECK(length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    kind TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(kind AS BLOB)) BETWEEN 1 AND 64),
    source_fingerprint BLOB NOT NULL
        CHECK(typeof(source_fingerprint) = 'blob' AND length(source_fingerprint) = 32),
    epoch INTEGER NOT NULL CHECK(typeof(epoch) = 'integer' AND epoch > 0),
    nonce BLOB NOT NULL CHECK(typeof(nonce) = 'blob' AND length(nonce) = 16),
    grant_binding BLOB NOT NULL
        CHECK(typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1))
) WITHOUT ROWID;

CREATE INDEX d10_grants_by_source_kind ON d10_grants(source_key, kind, enabled);
"#;

const COMPACT_SCHEMA: &str = r#"
CREATE TABLE d10_compact_blocks (
    block_id INTEGER NOT NULL PRIMARY KEY CHECK(typeof(block_id) = 'integer' AND block_id > 0),
    source_key INTEGER NOT NULL CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES d10_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    session_id TEXT
        CHECK(session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    access_domain TEXT NOT NULL COLLATE BINARY REFERENCES d10_grants(access_domain)
        CHECK(length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    grant_binding BLOB NOT NULL
        CHECK(typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    metadata_version INTEGER NOT NULL CHECK(metadata_version = 1),
    frame_version INTEGER NOT NULL CHECK(frame_version = 1),
    codec_id INTEGER NOT NULL CHECK(codec_id = 1),
    flags INTEGER NOT NULL CHECK(flags IN (0, 1, 2)),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 128),
    uncompressed_len INTEGER NOT NULL CHECK(uncompressed_len BETWEEN 1 AND 262144),
    compressed_len INTEGER NOT NULL CHECK(compressed_len BETWEEN 1 AND 524288),
    header_len INTEGER NOT NULL CHECK(header_len BETWEEN 88 AND 1112),
    first_observed_at_unix_ns INTEGER NOT NULL CHECK(first_observed_at_unix_ns >= 0),
    last_observed_at_unix_ns INTEGER NOT NULL
        CHECK(last_observed_at_unix_ns >= first_observed_at_unix_ns),
    archived_at_unix_ns INTEGER NOT NULL CHECK(archived_at_unix_ns >= 0),
    payload_sha256 BLOB NOT NULL
        CHECK(typeof(payload_sha256) = 'blob' AND length(payload_sha256) = 32),
    header_digest BLOB NOT NULL
        CHECK(typeof(header_digest) = 'blob' AND length(header_digest) = 32),
    frame BLOB NOT NULL
        CHECK(typeof(frame) = 'blob' AND length(frame) BETWEEN 1 AND 525400),
    CHECK(length(frame) = header_len + compressed_len)
);

CREATE INDEX d10_compact_blocks_by_owner_time
    ON d10_compact_blocks
       (source_key, session_id, access_domain, first_observed_at_unix_ns, block_id);
"#;

const CANDIDATE_SCHEMA: &str = r#"
CREATE TABLE d14_meta (
    singleton INTEGER NOT NULL PRIMARY KEY CHECK(singleton = 1),
    history_watermark INTEGER NOT NULL CHECK(history_watermark >= 0),
    admitted_batches INTEGER NOT NULL CHECK(admitted_batches >= 0),
    hot_row_count INTEGER NOT NULL CHECK(hot_row_count >= 0)
);
INSERT INTO d14_meta(singleton, history_watermark, admitted_batches, hot_row_count)
VALUES (1, 0, 0, 0);

CREATE TABLE d14_admitted_batches (
    request_id TEXT NOT NULL PRIMARY KEY COLLATE BINARY
        CHECK(length(CAST(request_id AS BLOB)) BETWEEN 1 AND 256),
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    sequence INTEGER NOT NULL REFERENCES d10_batches(sequence),
    expected_cursor TEXT,
    next_cursor TEXT NOT NULL COLLATE BINARY,
    observation_count INTEGER NOT NULL CHECK(observation_count BETWEEN 1 AND 4096),
    UNIQUE(source_key, sequence)
) WITHOUT ROWID;

CREATE INDEX d14_admitted_batches_by_source_sequence
    ON d14_admitted_batches(source_key, sequence DESC);

CREATE TABLE d14_hot_rows (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    session_id TEXT
        CHECK(session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    scope TEXT NOT NULL CHECK(scope IN ('source','session')),
    kind_name TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(kind_name AS BLOB)) BETWEEN 1 AND 64),
    observed_at_unix_ns INTEGER NOT NULL CHECK(observed_at_unix_ns >= 0),
    history_sequence INTEGER NOT NULL CHECK(history_sequence > 0),
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    kind_json TEXT NOT NULL,
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    payload BLOB NOT NULL CHECK(typeof(payload) = 'blob'),
    PRIMARY KEY(source_key, event_id, revision)
) WITHOUT ROWID;

CREATE TABLE d14_event_revisions (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 4294967295),
    history_sequence INTEGER NOT NULL CHECK(history_sequence > 0),
    PRIMARY KEY(source_key, event_id, revision)
) WITHOUT ROWID;

CREATE TABLE d14_directory (
    block_id INTEGER NOT NULL PRIMARY KEY
        REFERENCES d10_compact_blocks(block_id)
        CHECK(block_id > 0),
    source_key INTEGER NOT NULL,
    session_id TEXT,
    access_domain TEXT NOT NULL COLLATE BINARY,
    grant_binding BLOB NOT NULL
        CHECK(typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    low_observed_at_unix_ns INTEGER NOT NULL CHECK(low_observed_at_unix_ns >= 0),
    low_event_id TEXT NOT NULL COLLATE BINARY,
    low_revision INTEGER NOT NULL CHECK(low_revision BETWEEN 0 AND 4294967295),
    high_observed_at_unix_ns INTEGER NOT NULL CHECK(high_observed_at_unix_ns >= 0),
    high_event_id TEXT NOT NULL COLLATE BINARY,
    high_revision INTEGER NOT NULL CHECK(high_revision BETWEEN 0 AND 4294967295),
    min_history_sequence INTEGER NOT NULL CHECK(min_history_sequence > 0),
    max_history_sequence INTEGER NOT NULL CHECK(max_history_sequence >= min_history_sequence),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 128),
    CHECK((low_observed_at_unix_ns, low_event_id, low_revision)
          <= (high_observed_at_unix_ns, high_event_id, high_revision))
);

CREATE INDEX d14_directory_by_owner_high ON d14_directory(
    source_key, session_id, access_domain, grant_binding,
    high_observed_at_unix_ns DESC, high_event_id COLLATE BINARY DESC,
    high_revision DESC, block_id DESC
);

CREATE TABLE d14_locator_maps (
    block_id INTEGER NOT NULL PRIMARY KEY
        REFERENCES d10_compact_blocks(block_id) CHECK(block_id > 0),
    source_key INTEGER NOT NULL CHECK(typeof(source_key) = 'integer' AND source_key > 0)
        REFERENCES d10_sources(source_key),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 128),
    map_version INTEGER NOT NULL CHECK(map_version = 1),
    map_uncompressed_len INTEGER NOT NULL
        CHECK(map_uncompressed_len BETWEEN 1 AND 49152),
    map_digest BLOB NOT NULL
        CHECK(typeof(map_digest) = 'blob' AND length(map_digest) = 32),
    locator_frame BLOB NOT NULL
        CHECK(typeof(locator_frame) = 'blob' AND length(locator_frame) BETWEEN 1 AND 49152)
) WITHOUT ROWID;

CREATE TABLE d14_compaction_journal (
    journal_id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    source_key INTEGER NOT NULL,
    source_id TEXT NOT NULL,
    access_domain TEXT NOT NULL COLLATE BINARY,
    grant_binding BLOB NOT NULL CHECK(length(grant_binding) = 32),
    block_ids_json TEXT NOT NULL,
    created_at_unix_ns INTEGER NOT NULL
);

CREATE TABLE d14_payloads (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    event_id TEXT NOT NULL COLLATE BINARY,
    revision INTEGER NOT NULL CHECK(revision = 0),
    request_id TEXT NOT NULL REFERENCES d14_admitted_batches(request_id),
    history_sequence INTEGER NOT NULL CHECK(history_sequence > 0),
    archive_block_id INTEGER REFERENCES d10_compact_blocks(block_id),
    archive_record_ordinal INTEGER
        CHECK(archive_record_ordinal IS NULL OR archive_record_ordinal BETWEEN 0 AND 127),
    grant_access_domain TEXT NOT NULL COLLATE BINARY REFERENCES d10_grants(access_domain),
    grant_binding BLOB NOT NULL CHECK(typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    payload_digest BLOB NOT NULL CHECK(typeof(payload_digest) = 'blob' AND length(payload_digest) = 32),
    frame_digest BLOB NOT NULL CHECK(typeof(frame_digest) = 'blob' AND length(frame_digest) = 32),
    uncompressed_len INTEGER NOT NULL CHECK(typeof(uncompressed_len) = 'integer' AND uncompressed_len BETWEEN 1 AND 24576),
    payload_frame BLOB NOT NULL CHECK(typeof(payload_frame) = 'blob' AND length(payload_frame) BETWEEN 1 AND 32768),
    PRIMARY KEY(source_key, event_id, revision),
    CHECK((archive_block_id IS NULL) = (archive_record_ordinal IS NULL))
) WITHOUT ROWID;
CREATE INDEX d14_payloads_by_request ON d14_payloads(request_id, source_key, event_id);
"#;

#[derive(Debug)]
pub(crate) enum CandidateError {
    Invalid(String),
    Corrupt(String),
    Denied(String),
    GrantChanged,
    BudgetIncomplete,
    Busy(String),
    Sqlite(rusqlite::Error),
    D10(D10Error),
    Serialization(serde_json::Error),
}

impl Display for CandidateError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid candidate input: {m}"),
            Self::Corrupt(m) => write!(f, "corrupt candidate archive: {m}"),
            Self::Denied(m) => write!(f, "candidate authorization denied: {m}"),
            Self::GrantChanged => f.write_str("grant changed or revoked"),
            Self::BudgetIncomplete => f.write_str("candidate bounded read incomplete"),
            Self::Busy(m) => write!(f, "candidate busy: {m}"),
            Self::Sqlite(e) => write!(f, "sqlite failed: {e}"),
            Self::D10(e) => write!(f, "D10 failed: {e}"),
            Self::Serialization(e) => write!(f, "serialization failed: {e}"),
        }
    }
}

impl std::error::Error for CandidateError {}

fn checkpoint_truncate_connection(connection: &Connection) -> Result<(), CandidateError> {
    let (busy, log_frames, checkpointed): (i64, i64, i64) =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 {
        return Err(CandidateError::Busy(format!(
            "WAL checkpoint busy: log_frames={log_frames} checkpointed={checkpointed}"
        )));
    }
    Ok(())
}

impl From<rusqlite::Error> for CandidateError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<D10Error> for CandidateError {
    fn from(error: D10Error) -> Self {
        match error {
            D10Error::GrantChanged => Self::GrantChanged,
            D10Error::ScopeDenied => Self::Denied("D10 scope denied".into()),
            other => Self::D10(other),
        }
    }
}

impl From<serde_json::Error> for CandidateError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<CandidateError> for D11Error {
    fn from(error: CandidateError) -> Self {
        match error {
            CandidateError::Invalid(_) => Self::Invalid("D14 candidate input failed validation"),
            CandidateError::Corrupt(_) => Self::Corrupt("D14 candidate persisted state is corrupt"),
            CandidateError::Denied(_) => Self::Denied("D14 candidate authorization denied"),
            CandidateError::GrantChanged => Self::GrantChanged,
            CandidateError::BudgetIncomplete => Self::BudgetIncomplete,
            CandidateError::Sqlite(e) => Self::Sqlite(e),
            CandidateError::Serialization(e) => Self::Serialization(e),
            CandidateError::Busy(message) => {
                Self::Evidence(format!("D14 candidate busy: {message}"))
            }
            CandidateError::D10(error) => {
                Self::Evidence(format!("D14 candidate D10 failure: {error}"))
            }
        }
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn kind_name(kind: &ObservationKind) -> Result<String, CandidateError> {
    let value = serde_json::to_value(kind)?;
    value
        .get("kind")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| CandidateError::Invalid("observation kind tag missing".into()))
}

fn grant_observation_kind(kind: GrantKind) -> Option<&'static str> {
    match kind {
        GrantKind::Content(ContentKind::PiMcpDetail) => Some("tool"),
        GrantKind::Content(
            ContentKind::PiUserText
            | ContentKind::PiEditDetail
            | ContentKind::ClaudeMcpPayload
            | ContentKind::CodexUserText
            | ContentKind::ClaudeUserText
            | ContentKind::KiroUserText
            | ContentKind::OpenCodeUserText
            | ContentKind::CodexMcpPayload
            | ContentKind::CodexEditDetail
            | ContentKind::ClaudeEditDetail
            | ContentKind::OpenCodeEditDetail
            | ContentKind::CodexCommandDetail
            | ContentKind::TelemetrySpanPayload
            | ContentKind::EvalResultDetail
            | ContentKind::TelemetryLogText
            | ContentKind::GenericUserText,
        ) => None,
        GrantKind::Metadata(MetadataGrantKind::Usage) => Some("usage"),
        GrantKind::Metadata(MetadataGrantKind::TraceSpan) => Some("trace_span"),
        GrantKind::Metadata(MetadataGrantKind::MetricPoint) => Some("metric_point"),
        GrantKind::Metadata(MetadataGrantKind::TraceSpanSummary) => Some("trace_span_summary"),
    }
}

fn parse_grant_kind(kind: &str) -> Result<GrantKind, CandidateError> {
    for metadata in [
        MetadataGrantKind::Usage,
        MetadataGrantKind::TraceSpan,
        MetadataGrantKind::MetricPoint,
        MetadataGrantKind::TraceSpanSummary,
    ] {
        if metadata.as_str() == kind {
            return Ok(GrantKind::Metadata(metadata));
        }
    }
    let content: ContentKind =
        serde_json::from_value(serde_json::Value::String(kind.to_owned()))
            .map_err(|_| CandidateError::Corrupt(format!("unknown grant kind {kind}")))?;
    Ok(GrantKind::Content(content))
}

pub(crate) struct CandidateStore {
    connection: Connection,
    path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CandidateCompaction {
    pub(crate) blocks_written: usize,
    pub(crate) records_archived: usize,
    pub(crate) records_stayed_hot: usize,
    pub(crate) hot_envelope_bytes: usize,
    pub(crate) replayed_blocks: usize,
}

#[derive(Clone, Debug)]
pub(crate) enum CandidateReplay {
    Hot {
        observation: StoredObservation,
    },
    Archived {
        observation: StoredObservation,
        block_id: i64,
        record_ordinal: u8,
    },
    Tombstone,
    Retired,
}

impl CandidateStore {
    pub(crate) fn create_fresh(path: &Path) -> Result<Self, String> {
        if path.exists() {
            return Err(format!("candidate path already exists: {}", path.display()));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create candidate parent: {e}"))?;
        }
        let connection = Connection::open(path).map_err(|e| format!("open candidate: {e}"))?;
        enforce_owner_only_database_files(path)?;
        configure_connection(&connection)?;
        enforce_owner_only_database_files(path)?;
        connection
            .execute_batch(COMMON_SCHEMA)
            .map_err(|e| format!("install D10 common schema: {e}"))?;
        connection
            .execute_batch(COMPACT_SCHEMA)
            .map_err(|e| format!("install D10 compact schema: {e}"))?;
        connection
            .execute_batch(CANDIDATE_SCHEMA)
            .map_err(|e| format!("install candidate schema: {e}"))?;
        connection
            .execute_batch(&format!(
                "PRAGMA user_version = {CANDIDATE_SCHEMA_VERSION};"
            ))
            .map_err(|e| format!("set candidate user_version: {e}"))?;
        Ok(Self {
            connection,
            path: path.to_path_buf(),
        })
    }

    pub(crate) fn open_existing(path: &Path) -> Result<Self, String> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|e| format!("open candidate existing: {e}"))?;
        enforce_owner_only_database_files(path)?;
        let mut store = Self {
            connection,
            path: path.to_path_buf(),
        };
        let version: i64 = store
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| format!("candidate user_version query: {e}"))?;
        if version != CANDIDATE_SCHEMA_VERSION {
            return Err(format!("unexpected candidate user_version {version}"));
        }
        store
            .recover_compaction_journals()
            .map_err(|error| format!("recover candidate compaction journal on open: {error}"))?;
        Ok(store)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn diagnostic_connection(&self) -> &Connection {
        &self.connection
    }

    fn history_watermark(&self) -> Result<i64, CandidateError> {
        self.connection
            .query_row(
                "SELECT history_watermark FROM d14_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| CandidateError::Corrupt("d14_meta singleton missing".into()))
    }

    pub(crate) fn snapshot(&self) -> Result<RangeSnapshot, CandidateError> {
        let watermark = self.history_watermark()?;
        let snapshot_id = ReadSnapshot::from(u64::try_from(watermark.max(0)).unwrap_or(0));
        Ok(RangeSnapshot {
            snapshot_id,
            history_watermark: watermark,
        })
    }

    fn hot_row_count(&self) -> Result<i64, CandidateError> {
        self.connection
            .query_row(
                "SELECT hot_row_count FROM d14_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| CandidateError::Corrupt("d14_meta singleton missing".into()))
    }

    fn register_source_in(connection: &Connection, source_id: &str) -> Result<i64, CandidateError> {
        if let Some(key) = connection
            .query_row(
                "SELECT source_key FROM d10_sources WHERE source_id = ?1",
                [source_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(key);
        }
        let next: i64 = connection.query_row(
            "SELECT COALESCE(MAX(source_key), 0) + 1 FROM d10_sources",
            [],
            |row| row.get(0),
        )?;
        connection.execute(
            "INSERT INTO d10_sources(source_key, source_id) VALUES (?1, ?2)",
            params![next, source_id],
        )?;
        Ok(next)
    }

    pub(crate) fn persist_content_grant(
        &mut self,
        scope: &ContentGrantScope,
        epoch: i64,
        nonce: [u8; 16],
    ) -> Result<GrantHandle, String> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("start content grant tx: {e}"))?;
        Self::register_source_in(&transaction, scope.source_id().as_str())
            .map_err(|e| e.to_string())?;
        let handle = archive_lab::persist_grant(&transaction, scope, None, epoch, nonce)
            .map_err(|e| format!("persist content grant: {e}"))?;
        transaction
            .commit()
            .map_err(|e| format!("commit content grant: {e}"))?;
        Ok(handle)
    }

    pub(crate) fn persist_metadata_grant(
        &mut self,
        scope: &MetadataGrantScope,
        epoch: i64,
        nonce: [u8; 16],
    ) -> Result<GrantHandle, String> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("start metadata grant tx: {e}"))?;
        Self::register_source_in(&transaction, scope.source_id().as_str())
            .map_err(|e| e.to_string())?;
        let handle = archive_lab::persist_metadata_grant(&transaction, scope, None, epoch, nonce)
            .map_err(|e| format!("persist metadata grant: {e}"))?;
        transaction
            .commit()
            .map_err(|e| format!("commit metadata grant: {e}"))?;
        Ok(handle)
    }

    pub(crate) fn access_domain_for(&self, handle: &GrantHandle) -> Result<String, CandidateError> {
        let auth = archive_lab::authenticate_grant(&self.connection, handle)?;
        Ok(auth.access_domain)
    }

    pub(crate) fn revoke_access_domain(
        &mut self,
        access_domain: &str,
    ) -> Result<(), CandidateError> {
        archive_lab::revoke_grant(&self.connection, access_domain)?;
        Ok(())
    }

    pub(crate) fn revoke_grant_handle(&mut self, handle: &GrantHandle) -> Result<(), String> {
        let domain = self.access_domain_for(handle).map_err(|e| e.to_string())?;
        self.revoke_access_domain(&domain)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn authenticate_session(
        &self,
        handle: &GrantHandle,
        session_id: Option<String>,
    ) -> Result<AuthenticatedGrant, CandidateError> {
        let mut session_handle = handle.clone();
        session_handle.session_id = session_id;
        Ok(archive_lab::authenticate_grant(
            &self.connection,
            &session_handle,
        )?)
    }

    fn session_handle(handle: &GrantHandle, session_id: Option<String>) -> GrantHandle {
        let mut session_handle = handle.clone();
        session_handle.session_id = session_id;
        session_handle
    }

    fn grant_handle_from_access_domain(
        connection: &Connection,
        access_domain: &str,
        session_id: Option<String>,
    ) -> Result<GrantHandle, CandidateError> {
        type Row = (String, String, Vec<u8>, i64, Vec<u8>);
        let row: Option<Row> = connection
            .query_row(
                "SELECT source_id, kind, source_fingerprint, epoch, nonce
                 FROM d10_grants WHERE access_domain = ?1",
                [access_domain],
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
        let Some((source_id, kind, fingerprint, epoch, nonce)) = row else {
            return Err(CandidateError::GrantChanged);
        };
        let fingerprint: [u8; 32] = fingerprint
            .try_into()
            .map_err(|_| CandidateError::Corrupt("grant fingerprint length".into()))?;
        let nonce: [u8; 16] = nonce
            .try_into()
            .map_err(|_| CandidateError::Corrupt("grant nonce length".into()))?;
        Ok(GrantHandle {
            source_id,
            session_id,
            kind: parse_grant_kind(&kind)?,
            source_fingerprint: fingerprint,
            epoch,
            nonce,
        })
    }

    pub(crate) fn admit_batch(
        &mut self,
        batch: &ObservationBatch,
    ) -> Result<AdmissionOutcome, String> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("start candidate admission tx: {e}"))?;
        let outcome = Self::admit_batch_in(&transaction, batch).map_err(|e| e.to_string())?;
        d08r_fault_point("admit-before-commit");
        transaction
            .commit()
            .map_err(|e| format!("commit candidate admission: {e}"))?;
        d08r_fault_point("admit-after-commit");
        Ok(outcome)
    }

    fn admit_batch_in(
        connection: &Connection,
        batch: &ObservationBatch,
    ) -> Result<AdmissionOutcome, CandidateError> {
        if batch.source_id.is_empty() || batch.observations.is_empty() {
            return Err(CandidateError::Invalid(
                "candidate batch requires source and observations".into(),
            ));
        }
        let existing: Option<(i64, i64)> = connection
            .query_row(
                "SELECT source_key, sequence FROM d14_admitted_batches WHERE request_id = ?1",
                [&batch.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((source_key, sequence)) = existing {
            let source_id: String = connection.query_row(
                "SELECT source_id FROM d10_sources WHERE source_key = ?1",
                [source_key],
                |row| row.get(0),
            )?;
            if source_id != batch.source_id {
                return Err(CandidateError::Invalid(
                    "replayed request_id belongs to a different source".into(),
                ));
            }
            return Ok(AdmissionOutcome::Replay {
                sequence: HistorySequence::new(sequence).map_err(|_| {
                    CandidateError::Corrupt("admitted batch sequence invalid".into())
                })?,
            });
        }
        let source_key = Self::register_source_in(connection, &batch.source_id)?;
        let current_cursor: Option<String> = connection
            .query_row(
                "SELECT next_cursor FROM d14_admitted_batches
                 WHERE source_key = ?1 ORDER BY sequence DESC LIMIT 1",
                [source_key],
                |row| row.get(0),
            )
            .optional()?;
        if current_cursor != batch.expected_cursor {
            return Err(CandidateError::Invalid(format!(
                "source cursor mismatch for {}: expected {:?}, current {:?}",
                batch.source_id, batch.expected_cursor, current_cursor
            )));
        }
        let sequence: i64 = connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM d10_batches",
            [],
            |row| row.get(0),
        )?;
        connection.execute(
            "INSERT INTO d10_batches(sequence, source_key, next_cursor) VALUES (?1, ?2, ?3)",
            params![sequence, source_key, batch.next_cursor],
        )?;
        connection.execute(
            "INSERT INTO d14_admitted_batches
             (request_id, source_key, sequence, expected_cursor, next_cursor, observation_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                batch.request_id,
                source_key,
                sequence,
                batch.expected_cursor,
                batch.next_cursor,
                batch.observations.len() as i64
            ],
        )?;
        let mut seen = BTreeSet::new();
        for observation in &batch.observations {
            if !seen.insert((observation.event_id.as_str(), observation.revision)) {
                return Err(CandidateError::Invalid(
                    "duplicate event/revision in candidate batch".into(),
                ));
            }
            let payload = serde_json::to_vec(observation)?;
            if payload.len() > 1024 * 1024 {
                return Err(CandidateError::Invalid(
                    "candidate hot payload exceeds 1 MiB".into(),
                ));
            }
            let digest = sha256(&payload);
            let kind = kind_name(&observation.kind)?;
            let kind_json = serde_json::to_string(&observation.kind)?;
            let scope = match observation.identity.scope {
                StoredScope::Source => "source",
                StoredScope::Session => "session",
            };
            if observation.observed_at_unix_ns > i64::MAX as u64 {
                return Err(CandidateError::Invalid(
                    "observation timestamp exceeds SQLite range".into(),
                ));
            }
            connection.execute(
                "INSERT INTO d14_hot_rows
                 (source_key, event_id, revision, session_id, scope, kind_name, observed_at_unix_ns,
                  history_sequence, worker_id, turn_id, operation_id, kind_json, event_digest, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    source_key,
                    observation.event_id,
                    i64::from(observation.revision),
                    observation.identity.session_id,
                    scope,
                    kind,
                    observation.observed_at_unix_ns as i64,
                    sequence,
                    observation.identity.worker_id,
                    observation.identity.turn_id,
                    observation.identity.operation_id,
                    kind_json,
                    digest.as_slice(),
                    payload,
                ],
            )?;
            if observation.revision > 0 {
                connection.execute(
                    "INSERT INTO d14_event_revisions
                     (source_key, event_id, revision, history_sequence)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        source_key,
                        observation.event_id,
                        i64::from(observation.revision),
                        sequence,
                    ],
                )?;
            }
        }
        connection.execute(
            "UPDATE d14_meta SET history_watermark = ?1,
                 admitted_batches = admitted_batches + 1,
                 hot_row_count = hot_row_count + ?2
             WHERE singleton = 1",
            params![sequence, batch.observations.len() as i64],
        )?;
        Ok(AdmissionOutcome::Committed {
            sequence: HistorySequence::new(sequence)
                .map_err(|_| CandidateError::Corrupt("committed batch sequence invalid".into()))?,
            inserted: batch.observations.len(),
        })
    }

    pub(crate) fn admit_telemetry_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
        payload_grant: Option<&GrantHandle>,
    ) -> Result<AdmissionOutcome, String> {
        TelemetryAdmission::Spans(binding, payloads)
            .encode(batch)
            .map_err(|error| format!("validate telemetry payload admission: {error}"))?;
        let mut prepared = Vec::with_capacity(payloads.len());
        for record in payloads {
            let payload_json = serde_json::to_string(&record.payload)
                .map_err(|error| format!("serialize validated telemetry payload: {error}"))?;
            let payload_bytes = payload_json.as_bytes();
            let frame = encode_telemetry_payload_frame(payload_bytes)?;
            let frame_digest = telemetry_frame_digest(&frame);
            prepared.push(PreparedTelemetryPayload {
                event_id: record.event_id.clone(),
                payload_digest: telemetry_payload_digest(payload_bytes),
                frame_digest,
                uncompressed_len: payload_bytes.len(),
                frame,
            });
        }

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("start telemetry candidate tx: {e}"))?;
        let authenticated_grant = if prepared.is_empty() {
            None
        } else {
            let grant = payload_grant.ok_or_else(|| {
                "telemetry payload archive requires an explicit content grant".to_owned()
            })?;
            Some(
                authenticate_telemetry_payload_grant(&transaction, binding, grant)
                    .map_err(|error| format!("authenticate telemetry payload grant: {error}"))?,
            )
        };
        let outcome = Self::admit_batch_in(&transaction, batch).map_err(|e| e.to_string())?;
        let source_key: i64 = transaction
            .query_row(
                "SELECT source_key FROM d10_sources WHERE source_id = ?1",
                [&batch.source_id],
                |row| row.get(0),
            )
            .map_err(|error| format!("resolve telemetry payload source key: {error}"))?;
        let batch_sequence: i64 = transaction
            .query_row(
                "SELECT sequence FROM d14_admitted_batches
                 WHERE request_id = ?1 AND source_key = ?2",
                params![batch.request_id, source_key],
                |row| row.get(0),
            )
            .map_err(|error| format!("resolve telemetry payload batch sequence: {error}"))?;
        if authenticated_grant
            .as_ref()
            .is_some_and(|auth| auth.source_key != source_key)
        {
            return Err("telemetry payload grant resolved to a different source".into());
        }

        if matches!(outcome, AdmissionOutcome::Replay { .. }) {
            verify_telemetry_payload_replay(
                &transaction,
                batch,
                source_key,
                authenticated_grant.as_ref(),
                &prepared,
            )
            .map_err(|error| format!("verify telemetry payload replay: {error}"))?;
        } else if let Some(auth) = authenticated_grant.as_ref() {
            for payload in &prepared {
                transaction
                    .execute(
                        "INSERT INTO d14_payloads
                         (source_key, event_id, revision, request_id, history_sequence,
                          archive_block_id, archive_record_ordinal, grant_access_domain,
                          grant_binding, payload_digest, frame_digest, uncompressed_len, payload_frame)
                         VALUES (?1, ?2, 0, ?3, ?4, NULL, NULL, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            source_key,
                            payload.event_id,
                            batch.request_id,
                            batch_sequence,
                            auth.owner.access_domain(),
                            auth.grant_binding.as_slice(),
                            payload.payload_digest.as_slice(),
                            payload.frame_digest.as_slice(),
                            payload.uncompressed_len as i64,
                            payload.frame,
                        ],
                    )
                    .map_err(|error| format!("insert telemetry payload frame: {error}"))?;
            }
        }
        d08r_fault_point("telemetry-before-commit");
        transaction
            .commit()
            .map_err(|e| format!("commit telemetry candidate tx: {e}"))?;
        d08r_fault_point("telemetry-after-commit");
        Ok(outcome)
    }

    pub(crate) fn read_telemetry_payload(
        &self,
        binding: &TelemetryBinding,
        event_id: &str,
        grant: &GrantHandle,
    ) -> Result<Option<TelemetryPayload>, String> {
        let auth = authenticate_telemetry_payload_grant(&self.connection, binding, grant)
            .map_err(|error| format!("authenticate telemetry payload read: {error}"))?;
        let stored: Option<StoredTelemetryPayloadRead> = self
            .connection
            .query_row(
                "SELECT grant_access_domain, grant_binding, payload_digest, frame_digest,
                        uncompressed_len,
                        CASE WHEN typeof(payload_frame) = 'blob'
                                  AND length(payload_frame) BETWEEN 1 AND ?3
                                  AND uncompressed_len BETWEEN 1 AND ?4
                             THEN payload_frame END,
                        request_id, history_sequence, archive_block_id, archive_record_ordinal
                 FROM d14_payloads
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = 0",
                params![
                    auth.source_key,
                    event_id,
                    MAX_TELEMETRY_PAYLOAD_FRAME_BYTES as i64,
                    MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES as i64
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
                    ))
                },
            )
            .optional()
            .map_err(|error| format!("read telemetry payload row: {error}"))?;
        let Some((
            access_domain,
            binding_bytes,
            payload_digest,
            frame_digest,
            uncompressed_len,
            frame,
            request_id,
            history_sequence,
            archive_block_id,
            archive_record_ordinal,
        )) = stored
        else {
            return Ok(None);
        };
        if access_domain != auth.owner.access_domain()
            || binding_bytes.as_slice() != auth.grant_binding.as_slice()
        {
            return Err("telemetry payload grant does not own the archived row".into());
        }
        // SQL checks the frame length before returning a BLOB to materialize.
        let frame = frame.ok_or("telemetry payload stored frame bounds")?;
        if !telemetry_payload_matches_admitted_observation(
            &self.connection,
            None,
            auth.source_key,
            event_id,
            0,
            &request_id,
            history_sequence,
            archive_block_id,
            archive_record_ordinal,
        )
        .map_err(|error| error.to_string())?
        {
            return Err("telemetry payload request/event mapping is inconsistent".into());
        }
        let payload_digest: [u8; 32] = payload_digest
            .try_into()
            .map_err(|_| "telemetry payload digest has invalid length".to_owned())?;
        let frame_digest: [u8; 32] = frame_digest
            .try_into()
            .map_err(|_| "telemetry payload frame digest has invalid length".to_owned())?;
        let uncompressed_len = usize::try_from(uncompressed_len)
            .map_err(|_| "telemetry payload declared length is invalid".to_owned())?;
        let bytes = decode_telemetry_payload_frame(
            &frame,
            uncompressed_len,
            &payload_digest,
            &frame_digest,
        )?;
        let payload: TelemetryPayload = serde_json::from_slice(&bytes)
            .map_err(|error| format!("decode typed telemetry payload: {error}"))?;
        payload
            .validate()
            .map_err(|error| format!("validate decoded telemetry payload: {error}"))?;
        if serde_json::to_vec(&payload).map_err(|error| error.to_string())? != bytes {
            return Err("telemetry payload JSON is not canonical".into());
        }
        Ok(Some(payload))
    }

    pub(crate) fn fixture_cursor(&self, source_id: &str) -> Result<Option<String>, String> {
        self.connection
            .query_row(
                "SELECT b.next_cursor
                 FROM d14_admitted_batches AS b
                 JOIN d10_sources AS s ON s.source_key = b.source_key
                 WHERE s.source_id = ?1
                 ORDER BY b.sequence DESC LIMIT 1",
                [source_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("candidate cursor query: {e}"))
    }

    pub(crate) fn compact_grant(
        &mut self,
        grant: &GrantHandle,
        sessions: &[Option<String>],
    ) -> Result<CandidateCompaction, String> {
        if grant.session_id.is_some() {
            return Err("compact_grant requires a session-less base grant handle".into());
        }
        self.recover_compaction_journals()
            .map_err(|e| e.to_string())?;
        let kind_name = grant_observation_kind(grant.kind)
            .ok_or_else(|| format!("unsupported candidate grant kind {:?}", grant.kind))?;
        let auth_base = archive_lab::authenticate_grant(&self.connection, grant)
            .map_err(|e| format!("authenticate candidate grant: {e}"))?;
        self.connection
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS d14_hot_rows_by_owner_time
                 ON d14_hot_rows(source_key, session_id, kind_name,
                    observed_at_unix_ns DESC, event_id COLLATE BINARY DESC, revision DESC);",
            )
            .map_err(|e| format!("create candidate hot index: {e}"))?;
        let mut next_block_id: i64 = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(block_id), 0) + 1 FROM d10_compact_blocks",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("candidate next block id: {e}"))?;
        let mut encoded_blocks = Vec::new();
        let mut encoded_block_ids = Vec::new();
        let mut report = CandidateCompaction::default();
        let mut hot_stay_count = 0usize;
        let mut hot_stay_bytes = 0usize;
        for session in sessions {
            let session_handle = Self::session_handle(grant, session.clone());
            let auth = archive_lab::authenticate_grant(&self.connection, &session_handle)
                .map_err(|e| format!("authenticate candidate owner grant: {e}"))?;
            if auth.source_key != auth_base.source_key
                || auth.owner.access_domain() != auth_base.owner.access_domain()
            {
                return Err("session handle resolved to a different candidate grant".into());
            }
            let rows = self
                .connection
                .prepare(
                    "SELECT event_id, revision, observed_at_unix_ns, history_sequence,
                            worker_id, turn_id, operation_id, event_digest, payload
                     FROM d14_hot_rows
                     WHERE source_key = ?1 AND session_id IS ?2 AND kind_name = ?3
                     ORDER BY observed_at_unix_ns ASC, event_id COLLATE BINARY ASC, revision ASC",
                )
                .map_err(|e| format!("prepare candidate compaction rows: {e}"))?
                .query_map(
                    params![auth.source_key, session.as_deref(), kind_name],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, Option<String>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, Vec<u8>>(7)?,
                            row.get::<_, Vec<u8>>(8)?,
                        ))
                    },
                )
                .map_err(|e| format!("query candidate compaction rows: {e}"))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("collect candidate compaction rows: {e}"))?;
            for chunk in rows.chunks(128) {
                let mut entries = Vec::with_capacity(chunk.len());
                for (ordinal, row) in chunk.iter().enumerate() {
                    let (
                        event_id,
                        revision,
                        observed_at,
                        sequence,
                        worker_id,
                        turn_id,
                        operation_id,
                        digest,
                        payload,
                    ) = row;
                    let event_digest: [u8; 32] = digest
                        .as_slice()
                        .try_into()
                        .map_err(|_| "candidate hot event digest is not 32 bytes".to_owned())?;
                    if sha256(payload) != event_digest {
                        return Err("candidate hot payload digest mismatch".into());
                    }
                    let envelope = EvidenceEnvelopeV4 {
                        history_sequence: u64::try_from(*sequence)
                            .map_err(|_| "candidate sequence negative".to_owned())?,
                        observed_at_unix_ns: u64::try_from(*observed_at)
                            .map_err(|_| "candidate observed timestamp negative".to_owned())?,
                        event_id: event_id.clone(),
                        revision: u32::try_from(*revision)
                            .map_err(|_| "candidate revision outside u32".to_owned())?,
                        event_digest,
                        worker_id: worker_id.clone(),
                        turn_id: turn_id.clone(),
                        operation_id: operation_id.clone(),
                        payload: payload.clone(),
                    }
                    .encode()
                    .map_err(|e| format!("encode candidate envelope: {e}"))?;
                    let record_digest = sha256(&envelope);
                    let locator = ObservationLocator {
                        source_key: auth.source_key,
                        session_id: session.clone(),
                        event_id: event_id.clone(),
                        revision: u32::try_from(*revision)
                            .map_err(|_| "candidate revision outside u32".to_owned())?,
                        history_sequence: u64::try_from(*sequence)
                            .map_err(|_| "candidate sequence negative".to_owned())?,
                        event_digest,
                        operation_id: operation_id.clone(),
                        observed_at_unix_ns: u64::try_from(*observed_at)
                            .map_err(|_| "candidate observed timestamp negative".to_owned())?,
                        worker_id: worker_id.clone(),
                        turn_id: turn_id.clone(),
                        state: LocatorState::Archive {
                            block_id: next_block_id,
                            record_ordinal: u8::try_from(ordinal)
                                .map_err(|_| "candidate ordinal outside u8".to_owned())?,
                            record_digest,
                        },
                    };
                    entries.push(CompactEntry {
                        locator,
                        envelope_bytes: envelope,
                    });
                }
                match archive_lab::encode_or_keep_hot_external(&auth, next_block_id, &entries)
                    .map_err(|e| format!("encode candidate compact block: {e}"))?
                {
                    BoundedEncodeOutcome::Encoded(encoded) => {
                        encoded_block_ids.push(next_block_id);
                        encoded_blocks.push(*encoded);
                        next_block_id += 1;
                    }
                    BoundedEncodeOutcome::StayedHot {
                        records,
                        hot_records,
                        hot_bytes,
                        ..
                    } => {
                        // These rows intentionally remain in the hot table and
                        // are counted as unsupported hot bytes.
                        hot_stay_count += records.len();
                        hot_stay_bytes += hot_bytes;
                        let _ = hot_records;
                    }
                }
            }
        }
        report.records_stayed_hot = hot_stay_count;
        report.hot_envelope_bytes = hot_stay_bytes;
        if encoded_blocks.is_empty() {
            let _ = checkpoint_truncate_connection(&self.connection);
            return Ok(report);
        }
        let journal_id: i64 = {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| format!("candidate compaction journal begin: {e}"))?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            let block_ids_json = serde_json::to_string(&encoded_block_ids)
                .map_err(|e| format!("candidate compaction journal encode: {e}"))?;
            transaction
                .execute(
                    "INSERT INTO d14_compaction_journal
                     (source_key, source_id, access_domain, grant_binding, block_ids_json, created_at_unix_ns)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        auth_base.source_key,
                        auth_base.owner.source_id(),
                        auth_base.owner.access_domain(),
                        auth_base.grant_binding.as_slice(),
                        block_ids_json,
                        now,
                    ],
                )
                .map_err(|e| format!("candidate compaction journal insert: {e}"))?;
            let id = transaction.last_insert_rowid();
            transaction
                .commit()
                .map_err(|e| format!("candidate compaction journal commit: {e}"))?;
            id
        };
        d08r_fault_point("compact-after-journal");
        let write_result = archive_lab::write_compact_blocks(
            &mut self.connection,
            Arm::ExternalInlineReplay,
            grant,
            &encoded_blocks,
        );
        match write_result {
            Ok(written) => {
                d08r_fault_point("compact-after-blocks");
                report.blocks_written = written.inserted_blocks;
                report.records_archived = written.inserted_records;
                report.replayed_blocks = written.replayed_blocks;
                self.recover_compaction_journals()
                    .map_err(|e| e.to_string())?;
                let journal_exists: Option<i64> = self
                    .connection
                    .query_row(
                        "SELECT 1 FROM d14_compaction_journal WHERE journal_id = ?1",
                        [journal_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| format!("candidate compaction journal lookup: {e}"))?;
                if journal_exists.is_some() {
                    self.connection
                        .execute(
                            "DELETE FROM d14_compaction_journal WHERE journal_id = ?1",
                            [journal_id],
                        )
                        .map_err(|e| format!("candidate compaction journal cleanup: {e}"))?;
                    let _ = checkpoint_truncate_connection(&self.connection);
                    return Err("candidate compaction recovery did not consume journal".into());
                }
                checkpoint_truncate_connection(&self.connection)
                    .map_err(|e| format!("candidate compaction checkpoint: {e}"))?;
                Ok(report)
            }
            Err(error) => {
                // D10 rejected the block set atomically; no blocks were inserted.
                self.connection
                    .execute(
                        "DELETE FROM d14_compaction_journal WHERE journal_id = ?1",
                        [journal_id],
                    )
                    .map_err(|e| format!("candidate compaction journal cleanup: {e}"))?;
                Err(format!("D10 write_compact_blocks: {error}"))
            }
        }
    }

    /// Restartable recovery for compaction block insertion/directory/hot-delete
    /// boundaries. A journal exists only while blocks may have been committed
    /// before hot rows and directory rows were reconciled.
    pub(crate) fn recover_compaction_journals(&mut self) -> Result<(), CandidateError> {
        loop {
            type Row = (i64, i64, String, String, Vec<u8>, String);
            let row: Option<Row> = self
                .connection
                .query_row(
                    "SELECT journal_id, source_key, source_id, access_domain, grant_binding, block_ids_json
                     FROM d14_compaction_journal ORDER BY journal_id LIMIT 1",
                    [],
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
            let Some((
                journal_id,
                journal_source_key,
                journal_source_id,
                journal_access_domain,
                journal_binding,
                ids_json,
            )) = row
            else {
                return Ok(());
            };
            let block_ids: Vec<i64> = serde_json::from_str(&ids_json)?;
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for block_id in block_ids {
                type BlockRow = (i64, String, Option<String>, String, Vec<u8>, i64, i64, i64);
                let block_row: Option<BlockRow> = transaction
                    .query_row(
                        "SELECT source_key, source_id, session_id, access_domain, grant_binding,
                                record_count, first_observed_at_unix_ns, last_observed_at_unix_ns
                         FROM d10_compact_blocks WHERE block_id = ?1",
                        [block_id],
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
                            ))
                        },
                    )
                    .optional()?;
                let Some((
                    block_source_key,
                    block_source_id,
                    session_id,
                    block_domain,
                    block_binding,
                    record_count,
                    first_observed,
                    last_observed,
                )) = block_row
                else {
                    continue;
                };
                if block_source_key != journal_source_key
                    || block_source_id != journal_source_id
                    || block_domain != journal_access_domain
                    || block_binding.as_slice() != journal_binding.as_slice()
                {
                    return Err(CandidateError::Corrupt(format!(
                        "journal block {block_id} ownership metadata mismatch"
                    )));
                }
                let block_binding: [u8; 32] = block_binding.try_into().map_err(|_| {
                    CandidateError::Corrupt(format!(
                        "journal block {block_id} grant binding length"
                    ))
                })?;
                // Directory recovery uses persisted block metadata and the
                // external locator map; it never decodes block content and does
                // not require the block grant to still be active.
                let keys = load_block_locator_keys(
                    &transaction,
                    block_id,
                    block_source_key,
                    record_count,
                    first_observed,
                    last_observed,
                )?;
                let directory = directory_row_from_keys(
                    block_id,
                    block_source_key,
                    session_id.as_deref(),
                    &block_domain,
                    block_binding,
                    record_count,
                    &keys,
                )?;
                transaction.execute(
                    "INSERT OR IGNORE INTO d14_directory
                     (block_id, source_key, session_id, access_domain, grant_binding,
                      low_observed_at_unix_ns, low_event_id, low_revision,
                      high_observed_at_unix_ns, high_event_id, high_revision,
                      min_history_sequence, max_history_sequence, record_count)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        directory.block_id,
                        directory.source_key,
                        directory.session_id,
                        directory.access_domain,
                        directory.grant_binding.as_slice(),
                        directory.low_observed,
                        directory.low_event_id,
                        directory.low_revision,
                        directory.high_observed,
                        directory.high_event_id,
                        directory.high_revision,
                        directory.min_sequence,
                        directory.max_sequence,
                        directory.record_count,
                    ],
                )?;
                for key in &keys {
                    bind_telemetry_payload_locator(&transaction, key)?;
                    let changed = transaction.execute(
                        "DELETE FROM d14_hot_rows
                         WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
                           AND session_id IS ?4",
                        params![
                            key.source_key,
                            key.event_id,
                            key.revision,
                            session_id.as_deref(),
                        ],
                    )?;
                    if changed > 0 {
                        transaction.execute(
                            "UPDATE d14_meta SET hot_row_count = hot_row_count - ?1 WHERE singleton = 1",
                            [changed as i64],
                        )?;
                    }
                }
            }
            transaction.execute(
                "DELETE FROM d14_compaction_journal WHERE journal_id = ?1",
                [journal_id],
            )?;
            d08r_fault_point("recovery-before-commit");
            transaction.commit()?;
        }
    }

    pub(crate) fn exact_replay(
        &self,
        handle: &GrantHandle,
        source_key: i64,
        event_id: &str,
        revision: u32,
    ) -> Result<Option<CandidateReplay>, CandidateError> {
        let session = handle.session_id.clone();
        let auth = archive_lab::authenticate_grant(&self.connection, handle)?;
        if auth.source_key != source_key {
            return Err(CandidateError::Denied("source key mismatch".into()));
        }
        type HotRow = (String, i64, Vec<u8>, Vec<u8>);
        let hot: Option<HotRow> = self
            .connection
            .query_row(
                "SELECT session_id, observed_at_unix_ns, event_digest, payload
                 FROM d14_hot_rows
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_key, event_id, i64::from(revision)],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        if let Some((_stored_session, _observed, digest, payload)) = hot {
            if digest.len() != 32 || sha256(&payload).as_slice() != digest.as_slice() {
                return Err(CandidateError::Corrupt(
                    "hot exact replay payload digest mismatch".into(),
                ));
            }
            let observation: StoredObservation = serde_json::from_slice(&payload)?;
            if observation.event_id != event_id || observation.revision != revision {
                return Err(CandidateError::Corrupt(
                    "hot exact replay payload key mismatch".into(),
                ));
            }
            if observation.identity.session_id != session {
                return Err(CandidateError::Denied(
                    "hot exact replay session outside grant owner".into(),
                ));
            }
            return Ok(Some(CandidateReplay::Hot { observation }));
        }
        let locator = match archive_lab::exact_lookup(
            &self.connection,
            Arm::ExternalInlineReplay,
            handle,
            source_key,
            event_id,
            revision,
        ) {
            Ok(locator) => locator,
            Err(D10Error::KeyNotFound) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let LocatorState::Archive {
            block_id,
            record_ordinal,
            ..
        } = locator.state
        else {
            return Err(CandidateError::Corrupt(
                "external replay lookup returned non-archive locator".into(),
            ));
        };
        let after = if block_id > 1 {
            Some(block_id - 1)
        } else {
            None
        };
        let page = archive_lab::bounded_block_iterator(&self.connection, handle, after, 1)?;
        let block = page
            .blocks
            .into_iter()
            .find(|block| block.block_id == block_id)
            .ok_or_else(|| CandidateError::Corrupt("archived replay block missing".into()))?;
        let entry = block
            .entries
            .into_iter()
            .find(|entry| {
                entry.locator.event_id == event_id
                    && entry.locator.revision == revision
                    && entry.locator.source_key == source_key
            })
            .ok_or_else(|| CandidateError::Corrupt("archived replay entry missing".into()))?;
        let envelope = EvidenceEnvelopeV4::decode(&entry.envelope_bytes)
            .map_err(|_| CandidateError::Corrupt("archived replay envelope invalid".into()))?;
        if envelope.event_id != event_id
            || envelope.revision != revision
            || sha256(&envelope.payload) != locator.event_digest
        {
            return Err(CandidateError::Corrupt(
                "archived replay envelope digest mismatch".into(),
            ));
        }
        let observation: StoredObservation = serde_json::from_slice(&envelope.payload)?;
        if observation.event_id != event_id || observation.revision != revision {
            return Err(CandidateError::Corrupt(
                "archived replay payload key mismatch".into(),
            ));
        }
        if observation.identity.session_id != session {
            return Err(CandidateError::Denied(
                "archived replay session outside grant owner".into(),
            ));
        }
        Ok(Some(CandidateReplay::Archived {
            observation,
            block_id,
            record_ordinal,
        }))
    }

    pub(crate) fn check_integrity(&self) -> Result<(), String> {
        self.check_integrity_inner().map_err(|e| e.to_string())
    }

    fn check_integrity_inner(&self) -> Result<(), CandidateError> {
        let integrity: String = self
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err(CandidateError::Corrupt(format!(
                "sqlite integrity_check: {integrity}"
            )));
        }
        let version: i64 = self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != CANDIDATE_SCHEMA_VERSION {
            return Err(CandidateError::Corrupt(
                "candidate user_version mismatch".into(),
            ));
        }
        let block_rows: Vec<(i64, String, Option<String>)> = {
            let mut statement = self.connection.prepare(
                "SELECT block_id, access_domain, session_id
                     FROM d10_compact_blocks ORDER BY block_id",
            )?;
            let mapped = statement.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        let mut expected_revisions = BTreeSet::new();
        let mut archived_exact_keys = BTreeSet::new();
        let mut archived_observations: ArchivedObservationIndex = BTreeMap::new();
        for (block_id, access_domain, session_id) in block_rows {
            let block = archive_lab::verify_compact_block_persisted(&self.connection, block_id)?;
            if block.owner.access_domain() != access_domain
                || block.owner.session_id() != session_id.as_deref()
            {
                return Err(CandidateError::Corrupt(format!(
                    "block {block_id} metadata differs from persisted columns"
                )));
            }
            let expected = directory_row_from_decoded(&block)?;
            let directory = self.directory_row(block_id)?.ok_or_else(|| {
                CandidateError::Corrupt(format!("block {block_id} missing directory row"))
            })?;
            if directory != expected {
                return Err(CandidateError::Corrupt(format!(
                    "block {block_id} directory metadata mismatch"
                )));
            }
            let block_first = i64::try_from(block.first_observed_at_unix_ns)
                .map_err(|_| CandidateError::Corrupt("block observed bounds overflow".into()))?;
            let block_last = i64::try_from(block.last_observed_at_unix_ns)
                .map_err(|_| CandidateError::Corrupt("block observed bounds overflow".into()))?;
            let actual_keys = load_block_locator_keys(
                &self.connection,
                block_id,
                block.source_key,
                block.record_count as i64,
                block_first,
                block_last,
            )?;
            let mut expected_keys = Vec::with_capacity(block.entries.len());
            for (index, entry) in block.entries.iter().enumerate() {
                let locator = &entry.locator;
                let LocatorState::Archive {
                    record_ordinal,
                    record_digest,
                    ..
                } = locator.state
                else {
                    return Err(CandidateError::Corrupt(format!(
                        "block {block_id} locator entry is not archive"
                    )));
                };
                if usize::from(record_ordinal) != index {
                    return Err(CandidateError::Corrupt(format!(
                        "block {block_id} locator ordinal order mismatch"
                    )));
                }
                expected_keys.push(CandidateLocatorMapKeyRow {
                    source_key: locator.source_key,
                    block_id,
                    event_id: locator.event_id.clone(),
                    revision: i64::from(locator.revision),
                    event_digest: locator.event_digest,
                    record_digest,
                    record_ordinal,
                    observed_at_unix_ns: i64::try_from(locator.observed_at_unix_ns)
                        .map_err(|_| CandidateError::Corrupt("entry timestamp overflow".into()))?,
                    history_sequence: i64::try_from(locator.history_sequence)
                        .map_err(|_| CandidateError::Corrupt("entry sequence overflow".into()))?,
                });
            }
            if actual_keys != expected_keys {
                return Err(CandidateError::Corrupt(format!(
                    "block {block_id} locator map differs from decoded entries"
                )));
            }
            for key in &actual_keys {
                record_archived_observation(
                    &mut archived_exact_keys,
                    &mut archived_observations,
                    key,
                )?;
            }
            for entry in &block.entries {
                if entry.locator.revision > 0 {
                    expected_revisions.insert((
                        entry.locator.source_key,
                        entry.locator.event_id.clone(),
                        i64::from(entry.locator.revision),
                        i64::try_from(entry.locator.history_sequence).map_err(|_| {
                            CandidateError::Corrupt("revision index sequence overflow".into())
                        })?,
                    ));
                }
            }
        }
        let directory_orphans: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM d14_directory AS d
             LEFT JOIN d10_compact_blocks AS b ON b.block_id = d.block_id
             WHERE b.block_id IS NULL",
            [],
            |row| row.get(0),
        )?;
        if directory_orphans != 0 {
            return Err(CandidateError::Corrupt(
                "directory has orphan block rows".into(),
            ));
        }
        let locator_map_orphans: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM d14_locator_maps AS m
             LEFT JOIN d10_compact_blocks AS b ON b.block_id = m.block_id
             WHERE b.block_id IS NULL",
            [],
            |row| row.get(0),
        )?;
        if locator_map_orphans != 0 {
            return Err(CandidateError::Corrupt(
                "locator map index has orphan block rows".into(),
            ));
        }
        let missing_directory: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM d10_compact_blocks AS b
             LEFT JOIN d14_directory AS d ON d.block_id = b.block_id
             WHERE d.block_id IS NULL",
            [],
            |row| row.get(0),
        )?;
        if missing_directory != 0 {
            return Err(CandidateError::Corrupt(
                "compact blocks missing directory rows".into(),
            ));
        }
        let max_sequence: i64 = self.connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM d10_batches",
            [],
            |row| row.get(0),
        )?;
        if self.history_watermark()? != max_sequence {
            return Err(CandidateError::Corrupt(
                "candidate history watermark differs from admitted batches".into(),
            ));
        }
        let hot_count: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM d14_hot_rows", [], |row| row.get(0))?;
        if self.hot_row_count()? != hot_count {
            return Err(CandidateError::Corrupt(
                "candidate hot row counter mismatch".into(),
            ));
        }
        let hot_rows: Vec<(i64, String, i64, Vec<u8>, i64)> = {
            let mut statement = self.connection.prepare(
                "SELECT source_key, event_id, revision, event_digest, history_sequence
                 FROM d14_hot_rows ORDER BY source_key,event_id,revision",
            )?;
            let mapped = statement.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        let mut hot_payloads = self.connection.prepare(
            "SELECT payload FROM d14_hot_rows WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
        )?;
        for (source_key, event_id, revision, digest, sequence) in hot_rows {
            let payload: Vec<u8> = hot_payloads
                .query_row(params![source_key, event_id, revision], |row| row.get(0))?;
            if digest.len() != 32 || sha256(&payload).as_slice() != digest.as_slice() {
                return Err(CandidateError::Corrupt(
                    "hot row payload digest mismatch".into(),
                ));
            }
            if revision > 0 {
                expected_revisions.insert((source_key, event_id, revision, sequence));
            }
        }
        let indexed_revisions: BTreeSet<(i64, String, i64, i64)> = {
            let mut statement = self.connection.prepare(
                "SELECT source_key, event_id, revision, history_sequence
                 FROM d14_event_revisions",
            )?;
            let mapped = statement.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            mapped.collect::<Result<BTreeSet<_>, _>>()?
        };
        if indexed_revisions != expected_revisions {
            return Err(CandidateError::Corrupt(
                "candidate revision index differs from persisted revisions".into(),
            ));
        }
        let journal_count: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM d14_compaction_journal",
            [],
            |row| row.get(0),
        )?;
        if journal_count != 0 {
            return Err(CandidateError::Corrupt(
                "unrecovered candidate compaction journal".into(),
            ));
        }
        verify_telemetry_payload_storage(&self.connection, &archived_observations)?;
        Ok(())
    }

    fn directory_row(&self, block_id: i64) -> Result<Option<DirectoryRow>, CandidateError> {
        self.connection
            .query_row(
                "SELECT block_id, source_key, session_id, access_domain, grant_binding,
                        low_observed_at_unix_ns, low_event_id, low_revision,
                        high_observed_at_unix_ns, high_event_id, high_revision,
                        min_history_sequence, max_history_sequence, record_count
                 FROM d14_directory WHERE block_id = ?1",
                [block_id],
                directory_row_from_sql,
            )
            .optional()
            .map_err(Into::into)
    }

    pub(crate) fn query_candidate_in<F>(
        &self,
        query: &RangeHistoryQuery<'_>,
        snapshot: RangeSnapshot,
        project: F,
    ) -> Result<RangeHistoryResult, D11Error>
    where
        F: FnMut(&Observation) -> bool,
    {
        let transaction = self
            .diagnostic_connection()
            .unchecked_transaction()
            .map_err(D11Error::Sqlite)?;
        let result = query_candidate(&transaction, query, snapshot, project)?;
        transaction.commit().map_err(D11Error::Sqlite)?;
        Ok(result)
    }
}

type StoredTelemetryPayloadRead = (
    String,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    i64,
    Option<Vec<u8>>,
    String,
    i64,
    Option<i64>,
    Option<i64>,
);
type StoredTelemetryPayloadReplay = (
    String,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    i64,
    Option<Vec<u8>>,
    String,
    i64,
);
type TelemetryPayloadIntegrityRow = (
    i64,
    String,
    i64,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    String,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    i64,
    Option<Vec<u8>>,
    Option<i64>,
    Option<String>,
    Option<Vec<u8>>,
);

#[derive(Clone, Debug)]
struct PreparedTelemetryPayload {
    event_id: String,
    payload_digest: [u8; 32],
    frame_digest: [u8; 32],
    uncompressed_len: usize,
    frame: Vec<u8>,
}

fn authenticate_telemetry_payload_grant(
    connection: &Connection,
    binding: &TelemetryBinding,
    grant: &GrantHandle,
) -> Result<AuthenticatedGrant, CandidateError> {
    let scope = binding.grant_scope().map_err(|error| {
        CandidateError::Invalid(format!("invalid telemetry payload scope: {error}"))
    })?;
    if grant.kind != GrantKind::Content(ContentKind::TelemetrySpanPayload)
        || grant.source_id != scope.source_id().as_str()
        || grant.source_fingerprint != scope.source_fingerprint()
        || grant.session_id.is_some()
    {
        return Err(CandidateError::Denied(
            "telemetry payload grant does not match the binding".into(),
        ));
    }
    let authenticated = archive_lab::authenticate_grant(connection, grant)?;
    if authenticated.source_id != scope.source_id().as_str()
        || authenticated.session_id.is_some()
        || authenticated.owner.access_domain() != authenticated.access_domain
    {
        return Err(CandidateError::Denied(
            "authenticated telemetry payload grant has a different owner".into(),
        ));
    }
    Ok(authenticated)
}

fn verify_telemetry_payload_replay(
    connection: &Connection,
    batch: &ObservationBatch,
    source_key: i64,
    grant: Option<&AuthenticatedGrant>,
    expected: &[PreparedTelemetryPayload],
) -> Result<(), CandidateError> {
    let batch_sequence: i64 = connection.query_row(
        "SELECT sequence FROM d14_admitted_batches WHERE request_id = ?1 AND source_key = ?2",
        params![batch.request_id, source_key],
        |row| row.get(0),
    )?;
    let existing_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM d14_payloads WHERE request_id = ?1",
        [&batch.request_id],
        |row| row.get(0),
    )?;
    if usize::try_from(existing_count).ok() != Some(expected.len()) {
        return Err(CandidateError::Invalid(
            "replayed telemetry payload set differs from admitted payload rows".into(),
        ));
    }
    if expected.is_empty() {
        return Ok(());
    }
    let grant = grant.ok_or_else(|| {
        CandidateError::Denied(
            "replayed telemetry payloads require an active matching grant".into(),
        )
    })?;
    if grant.source_key != source_key {
        return Err(CandidateError::Denied(
            "replayed telemetry payload grant has a different source".into(),
        ));
    }
    for payload in expected {
        let stored: Option<StoredTelemetryPayloadReplay> = connection
            .query_row(
                "SELECT grant_access_domain, grant_binding, payload_digest, frame_digest,
                        uncompressed_len,
                        CASE WHEN typeof(payload_frame) = 'blob'
                                  AND length(payload_frame) BETWEEN 1 AND ?3
                                  AND uncompressed_len BETWEEN 1 AND ?4
                             THEN payload_frame END,
                        request_id, history_sequence
                 FROM d14_payloads
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = 0",
                params![
                    source_key,
                    payload.event_id,
                    MAX_TELEMETRY_PAYLOAD_FRAME_BYTES as i64,
                    MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES as i64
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
                    ))
                },
            )
            .optional()?;
        let Some((
            access_domain,
            binding,
            digest,
            frame_digest,
            declared_len,
            frame,
            request_id,
            stored_sequence,
        )) = stored
        else {
            return Err(CandidateError::Invalid(
                "replayed telemetry payload row is missing".into(),
            ));
        };
        let frame = frame.ok_or_else(|| {
            CandidateError::Corrupt("telemetry payload stored frame bounds".into())
        })?;
        if request_id != batch.request_id
            || stored_sequence != batch_sequence
            || access_domain != grant.access_domain
            || binding.as_slice() != grant.grant_binding.as_slice()
            || digest.as_slice() != payload.payload_digest.as_slice()
            || frame_digest.as_slice() != payload.frame_digest.as_slice()
            || usize::try_from(declared_len).ok() != Some(payload.uncompressed_len)
            || frame.as_slice() != payload.frame.as_slice()
        {
            return Err(CandidateError::Invalid(
                "replayed telemetry payload differs from its admitted frame or owner".into(),
            ));
        }
        verify_stored_telemetry_payload(&frame, declared_len, &digest, &frame_digest)?;
    }
    Ok(())
}

fn verify_telemetry_payload_storage(
    connection: &Connection,
    archived_observations: &ArchivedObservationIndex,
) -> Result<(), CandidateError> {
    // Keep only the current frame while validating the whole table; do not
    // collect one BLOB per stored payload before validating any of them.
    let mut statement = connection.prepare(
        "SELECT p.source_key, p.event_id, p.revision, p.request_id,
                    p.history_sequence, p.archive_block_id, p.archive_record_ordinal,
                    p.grant_access_domain, p.grant_binding, p.payload_digest, p.frame_digest,
                    p.uncompressed_len,
                    CASE WHEN typeof(p.payload_frame) = 'blob'
                              AND length(p.payload_frame) BETWEEN 1 AND ?1
                              AND p.uncompressed_len BETWEEN 1 AND ?2
                         THEN p.payload_frame END,
                    (SELECT g.source_key FROM d10_grants g WHERE g.access_domain = p.grant_access_domain),
                    (SELECT g.kind FROM d10_grants g WHERE g.access_domain = p.grant_access_domain),
                    (SELECT g.grant_binding FROM d10_grants g WHERE g.access_domain = p.grant_access_domain)
             FROM d14_payloads p ORDER BY p.source_key, p.event_id, p.revision",
    )?;
    let rows = statement.query_map(
        params![
            MAX_TELEMETRY_PAYLOAD_FRAME_BYTES as i64,
            MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES as i64
        ],
        |row| -> rusqlite::Result<TelemetryPayloadIntegrityRow> {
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
    )?;
    for row in rows {
        let (
            source_key,
            event_id,
            revision,
            request_id,
            history_sequence,
            archive_block_id,
            archive_record_ordinal,
            _access_domain,
            binding,
            digest,
            frame_digest,
            declared_len,
            frame,
            grant_source_key,
            grant_kind,
            stored_grant_binding,
        ) = row?;
        let frame = frame.ok_or_else(|| {
            CandidateError::Corrupt("telemetry payload stored frame bounds".into())
        })?;
        if grant_source_key != Some(source_key)
            || grant_kind.as_deref() != Some("telemetry.span_payload")
            || stored_grant_binding.as_deref() != Some(binding.as_slice())
            || !telemetry_payload_matches_admitted_observation(
                connection,
                Some(archived_observations),
                source_key,
                &event_id,
                revision,
                &request_id,
                history_sequence,
                archive_block_id,
                archive_record_ordinal,
            )?
        {
            return Err(CandidateError::Corrupt(
                "telemetry payload owner/event mapping is inconsistent".into(),
            ));
        }
        let bytes = verify_stored_telemetry_payload(&frame, declared_len, &digest, &frame_digest)?;
        let payload: TelemetryPayload = serde_json::from_slice(&bytes).map_err(|error| {
            CandidateError::Corrupt(format!("telemetry payload JSON is invalid: {error}"))
        })?;
        payload.validate().map_err(|error| {
            CandidateError::Corrupt(format!("telemetry payload fields are invalid: {error}"))
        })?;
        if serde_json::to_vec(&payload)? != bytes {
            return Err(CandidateError::Corrupt(
                "telemetry payload JSON is not canonical".into(),
            ));
        }
    }
    Ok(())
}

fn telemetry_payload_matches_admitted_observation(
    connection: &Connection,
    archived_observations: Option<&ArchivedObservationIndex>,
    source_key: i64,
    event_id: &str,
    revision: i64,
    request_id: &str,
    expected_history_sequence: i64,
    archive_block_id: Option<i64>,
    archive_record_ordinal: Option<i64>,
) -> Result<bool, CandidateError> {
    let sequence: Option<i64> = connection
        .query_row(
            "SELECT sequence FROM d14_admitted_batches
             WHERE request_id = ?1 AND source_key = ?2",
            params![request_id, source_key],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sequence) = sequence else {
        return Ok(false);
    };
    if sequence != expected_history_sequence {
        return Ok(false);
    }
    match (archive_block_id, archive_record_ordinal) {
        (None, None) => connection
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM d14_hot_rows
                     WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
                       AND history_sequence = ?4
                 )",
                params![source_key, event_id, revision, sequence],
                |row| row.get(0),
            )
            .map_err(Into::into),
        (Some(block_id), Some(ordinal)) => {
            let Ok(ordinal) = u8::try_from(ordinal) else {
                return Ok(false);
            };
            let key = (source_key, event_id.to_owned(), revision, sequence);
            if let Some(archived) = archived_observations {
                return Ok(archived.get(&key) == Some(&(block_id, ordinal)));
            }
            candidate_locator_map_contains(
                connection, source_key, block_id, event_id, revision, sequence, ordinal,
            )
        }
        _ => Ok(false),
    }
}

fn candidate_locator_map_contains(
    connection: &Connection,
    source_key: i64,
    block_id: i64,
    event_id: &str,
    revision: i64,
    history_sequence: i64,
    record_ordinal: u8,
) -> Result<bool, CandidateError> {
    type Header = (i64, i64, i64, i64);
    let header: Option<Header> = connection
        .query_row(
            "SELECT source_key, record_count, first_observed_at_unix_ns,
                    last_observed_at_unix_ns
             FROM d10_compact_blocks WHERE block_id = ?1",
            [block_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((stored_source_key, record_count, first_observed, last_observed)) = header else {
        return Ok(false);
    };
    if stored_source_key != source_key {
        return Ok(false);
    }
    let entries = archive_lab::load_candidate_locator_map(
        connection,
        block_id,
        source_key,
        record_count,
        first_observed,
        last_observed,
    )
    .map_err(map_d10)?;
    Ok(entries.iter().any(|entry| {
        entry.event_id == event_id
            && i64::from(entry.revision) == revision
            && entry.history_sequence == history_sequence
            && entry.record_ordinal == record_ordinal
    }))
}

fn verify_stored_telemetry_payload(
    frame: &[u8],
    declared_len: i64,
    payload_digest: &[u8],
    frame_digest: &[u8],
) -> Result<Vec<u8>, CandidateError> {
    let payload_digest: [u8; 32] = payload_digest.try_into().map_err(|_| {
        CandidateError::Corrupt("telemetry payload digest has invalid length".into())
    })?;
    let frame_digest = if frame_digest.is_empty() {
        telemetry_frame_digest(frame)
    } else {
        frame_digest.try_into().map_err(|_| {
            CandidateError::Corrupt("telemetry payload frame digest has invalid length".into())
        })?
    };
    let declared_len = usize::try_from(declared_len)
        .map_err(|_| CandidateError::Corrupt("telemetry payload length is invalid".into()))?;
    decode_telemetry_payload_frame(frame, declared_len, &payload_digest, &frame_digest)
        .map_err(CandidateError::Corrupt)
}

pub(crate) fn encode_telemetry_payload_frame(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.is_empty() || payload.len() > MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES {
        return Err("telemetry payload exceeds the bounded archive decode size".into());
    }
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3)
        .map_err(|error| format!("initialize telemetry payload compressor: {error}"))?;
    encoder
        .window_log(15)
        .map_err(|error| format!("bound telemetry payload compressor window: {error}"))?;
    encoder
        .include_checksum(true)
        .map_err(|error| format!("enable telemetry payload checksum: {error}"))?;
    encoder
        .set_pledged_src_size(Some(payload.len() as u64))
        .map_err(|error| format!("set telemetry payload frame size: {error}"))?;
    encoder
        .write_all(payload)
        .map_err(|error| format!("compress telemetry payload: {error}"))?;
    let frame = encoder
        .finish()
        .map_err(|error| format!("finish telemetry payload frame: {error}"))?;
    if frame.is_empty() || frame.len() > MAX_TELEMETRY_PAYLOAD_FRAME_BYTES {
        return Err("compressed telemetry payload frame exceeds its bound".into());
    }
    Ok(frame)
}

pub(crate) fn telemetry_payload_digest(payload: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-telemetry-payload/1\0");
    hash.update(payload);
    hash.finalize().into()
}

pub(crate) fn telemetry_frame_digest(frame: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(TELEMETRY_PAYLOAD_FRAME_DIGEST_DOMAIN);
    hash.update(frame);
    hash.finalize().into()
}

pub(crate) fn decode_telemetry_payload_frame(
    frame: &[u8],
    declared_len: usize,
    payload_digest: &[u8; 32],
    frame_digest: &[u8; 32],
) -> Result<Vec<u8>, String> {
    if declared_len == 0 || declared_len > MAX_TELEMETRY_PAYLOAD_UNCOMPRESSED_BYTES {
        return Err("telemetry payload declared length exceeds decode bound".into());
    }
    if frame.is_empty() || frame.len() > MAX_TELEMETRY_PAYLOAD_FRAME_BYTES {
        return Err("telemetry payload frame exceeds compressed decode bound".into());
    }
    if telemetry_frame_digest(frame) != *frame_digest {
        return Err("telemetry payload frame integrity check failed".into());
    }
    validate_telemetry_zstd_header(frame, declared_len)?;
    let mut decoder = zstd::stream::read::Decoder::with_buffer(frame)
        .map_err(|error| format!("initialize telemetry payload decoder: {error}"))?
        .single_frame();
    decoder
        .window_log_max(15)
        .map_err(|error| format!("set telemetry payload decoder window: {error}"))?;
    let mut output = Vec::with_capacity(declared_len);
    let mut chunk = [0u8; 8192];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                if output.len().saturating_add(read) > declared_len {
                    return Err("telemetry payload expansion exceeds declared length".into());
                }
                output.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("telemetry payload frame is corrupt: {error}")),
        }
    }
    decoder
        .finish_frame()
        .map_err(|error| format!("telemetry payload frame did not finish: {error}"))?;
    if !decoder.into_inner().is_empty() {
        return Err("telemetry payload frame has trailing bytes".into());
    }
    if output.len() != declared_len {
        return Err("telemetry payload decoded length differs from declaration".into());
    }
    if telemetry_payload_digest(&output) != *payload_digest {
        return Err("telemetry payload content integrity check failed".into());
    }
    Ok(output)
}

fn validate_telemetry_zstd_header(frame: &[u8], declared_len: usize) -> Result<(), String> {
    if frame.len() < 5 || frame[..4] != [0x28, 0xb5, 0x2f, 0xfd] {
        return Err("telemetry payload Zstd header is invalid".into());
    }
    let descriptor = frame[4];
    if descriptor & 0x08 != 0 || descriptor & 0x03 != 0 {
        return Err("telemetry payload Zstd frame uses reserved bits or dictionary".into());
    }
    let single_segment = descriptor & 0x20 != 0;
    let content_size_flag = descriptor >> 6;
    let mut offset = 5usize;
    if !single_segment {
        let window_descriptor = *frame
            .get(offset)
            .ok_or_else(|| "telemetry payload Zstd window is missing".to_owned())?;
        offset += 1;
        let exponent = u32::from(window_descriptor >> 3) + 10;
        let base = 1u64
            .checked_shl(exponent)
            .ok_or_else(|| "telemetry payload Zstd window overflows".to_owned())?;
        let window_size = base + (base >> 3) * u64::from(window_descriptor & 7);
        if window_size > 32_768 {
            return Err("telemetry payload Zstd window exceeds 32 KiB".into());
        }
    }
    let content_size_bytes = match content_size_flag {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let header_end = offset
        .checked_add(content_size_bytes)
        .ok_or_else(|| "telemetry payload Zstd header overflows".to_owned())?;
    if header_end > frame.len() {
        return Err("telemetry payload Zstd header is truncated".into());
    }
    if content_size_bytes != 0 {
        let content_size = match content_size_bytes {
            1 => u64::from(frame[offset]),
            2 => u64::from(u16::from_le_bytes([frame[offset], frame[offset + 1]])) + 256,
            4 => u64::from(u32::from_le_bytes([
                frame[offset],
                frame[offset + 1],
                frame[offset + 2],
                frame[offset + 3],
            ])),
            8 => u64::from_le_bytes(
                frame[offset..offset + 8]
                    .try_into()
                    .map_err(|_| "telemetry payload Zstd size is invalid".to_owned())?,
            ),
            _ => return Err("telemetry payload Zstd size is invalid".into()),
        };
        if content_size != declared_len as u64 {
            return Err("telemetry payload Zstd size differs from declaration".into());
        }
    }
    Ok(())
}

fn enforce_owner_only_database_files(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut paths = vec![path.to_path_buf()];
        for suffix in ["-wal", "-shm", "-journal"] {
            paths.push(PathBuf::from(format!("{}{suffix}", path.display())));
        }
        for candidate in paths {
            match std::fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600))
                        .map_err(|e| {
                            format!("set owner-only permissions on {}: {e}", candidate.display())
                        })?;
                }
                Ok(_) => {
                    return Err(format!(
                        "candidate database path is not a regular file: {}",
                        candidate.display()
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "inspect candidate database file {}: {error}",
                        candidate.display()
                    ));
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn configure_connection(connection: &Connection) -> Result<(), String> {
    connection
        .busy_timeout(Duration::from_secs(30))
        .map_err(|e| format!("candidate busy timeout: {e}"))?;
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA wal_autocheckpoint = 0;
             PRAGMA secure_delete = ON;
             PRAGMA trusted_schema = OFF;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| format!("candidate pragmas: {e}"))?;
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DirectoryRow {
    pub(crate) block_id: i64,
    pub(crate) source_key: i64,
    pub(crate) session_id: Option<String>,
    pub(crate) access_domain: String,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) low_observed: i64,
    pub(crate) low_event_id: String,
    pub(crate) low_revision: i64,
    pub(crate) high_observed: i64,
    pub(crate) high_event_id: String,
    pub(crate) high_revision: i64,
    pub(crate) min_sequence: i64,
    pub(crate) max_sequence: i64,
    pub(crate) record_count: i64,
}

fn directory_row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<DirectoryRow> {
    let binding: Vec<u8> = row.get(4)?;
    let binding: [u8; 32] = binding.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            4,
            rusqlite::types::Type::Blob,
            "directory grant binding length".into(),
        )
    })?;
    Ok(DirectoryRow {
        block_id: row.get(0)?,
        source_key: row.get(1)?,
        session_id: row.get(2)?,
        access_domain: row.get(3)?,
        grant_binding: binding,
        low_observed: row.get(5)?,
        low_event_id: row.get(6)?,
        low_revision: row.get(7)?,
        high_observed: row.get(8)?,
        high_event_id: row.get(9)?,
        high_revision: row.get(10)?,
        min_sequence: row.get(11)?,
        max_sequence: row.get(12)?,
        record_count: row.get(13)?,
    })
}

fn key_cmp(left: &(i64, &str, i64), right: &(i64, &str, i64)) -> Ordering {
    left.0
        .cmp(&right.0)
        .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
        .then_with(|| left.2.cmp(&right.2))
}

type ArchivedExactKey = (i64, String, i64);
type ArchivedObservationIndex = BTreeMap<(i64, String, i64, i64), (i64, u8)>;

fn record_archived_observation(
    archived_exact_keys: &mut BTreeSet<ArchivedExactKey>,
    archived_observations: &mut ArchivedObservationIndex,
    key: &CandidateLocatorMapKeyRow,
) -> Result<(), CandidateError> {
    if !archived_exact_keys.insert((key.source_key, key.event_id.clone(), key.revision)) {
        return Err(CandidateError::Corrupt(
            "duplicate archived exact key across locator maps".into(),
        ));
    }
    if archived_observations
        .insert(
            (
                key.source_key,
                key.event_id.clone(),
                key.revision,
                key.history_sequence,
            ),
            (key.block_id, key.record_ordinal),
        )
        .is_some()
    {
        return Err(CandidateError::Corrupt(
            "duplicate archived history slot".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CandidateLocatorMapKeyRow {
    source_key: i64,
    block_id: i64,
    event_id: String,
    revision: i64,
    event_digest: [u8; 32],
    record_digest: [u8; 32],
    record_ordinal: u8,
    observed_at_unix_ns: i64,
    history_sequence: i64,
}

fn load_block_locator_keys(
    connection: &rusqlite::Connection,
    block_id: i64,
    source_key: i64,
    record_count: i64,
    first_observed_at_unix_ns: i64,
    last_observed_at_unix_ns: i64,
) -> Result<Vec<CandidateLocatorMapKeyRow>, CandidateError> {
    let entries = archive_lab::load_candidate_locator_map(
        connection,
        block_id,
        source_key,
        record_count,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
    )
    .map_err(map_d10)?;
    Ok(entries
        .into_iter()
        .map(|entry| CandidateLocatorMapKeyRow {
            source_key: entry.source_key,
            block_id: entry.block_id,
            event_id: entry.event_id,
            revision: i64::from(entry.revision),
            event_digest: entry.event_digest,
            record_digest: entry.record_digest,
            record_ordinal: entry.record_ordinal,
            observed_at_unix_ns: entry.observed_at_unix_ns,
            history_sequence: entry.history_sequence,
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
fn bind_telemetry_payload_locator(
    connection: &Connection,
    key: &CandidateLocatorMapKeyRow,
) -> Result<(), CandidateError> {
    let existing: Option<(Option<i64>, Option<i64>)> = connection
        .query_row(
            "SELECT archive_block_id, archive_record_ordinal FROM d14_payloads
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
               AND history_sequence = ?4",
            params![
                key.source_key,
                key.event_id,
                key.revision,
                key.history_sequence
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match existing {
        None => Ok(()),
        Some((Some(block_id), Some(ordinal)))
            if block_id == key.block_id && ordinal == i64::from(key.record_ordinal) =>
        {
            Ok(())
        }
        Some((None, None)) => {
            let changed = connection.execute(
                "UPDATE d14_payloads SET archive_block_id = ?1, archive_record_ordinal = ?2
                 WHERE source_key = ?3 AND event_id = ?4 AND revision = ?5
                   AND history_sequence = ?6 AND archive_block_id IS NULL
                   AND archive_record_ordinal IS NULL",
                params![
                    key.block_id,
                    i64::from(key.record_ordinal),
                    key.source_key,
                    key.event_id,
                    key.revision,
                    key.history_sequence,
                ],
            )?;
            if changed == 1 {
                Ok(())
            } else {
                Err(CandidateError::Corrupt(
                    "telemetry payload locator update was not atomic".into(),
                ))
            }
        }
        Some(_) => Err(CandidateError::Corrupt(
            "telemetry payload locator conflicts with compact block".into(),
        )),
    }
}

fn directory_row_from_keys(
    block_id: i64,
    source_key: i64,
    session_id: Option<&str>,
    access_domain: &str,
    grant_binding: [u8; 32],
    record_count: i64,
    keys: &[CandidateLocatorMapKeyRow],
) -> Result<DirectoryRow, CandidateError> {
    if !(1..=128).contains(&record_count) || keys.len() as i64 != record_count {
        return Err(CandidateError::Corrupt(
            "external locator directory row is incomplete".into(),
        ));
    }
    let mut low: Option<(i64, String, i64)> = None;
    let mut high: Option<(i64, String, i64)> = None;
    let mut min_sequence = i64::MAX;
    let mut max_sequence = 0i64;
    for key in keys {
        let bounds_key = (key.observed_at_unix_ns, key.event_id.clone(), key.revision);
        if low
            .as_ref()
            .map(|existing| {
                key_cmp(
                    &(bounds_key.0, &bounds_key.1, bounds_key.2),
                    &(existing.0, &existing.1, existing.2),
                ) == Ordering::Less
            })
            .unwrap_or(true)
        {
            low = Some(bounds_key.clone());
        }
        if high
            .as_ref()
            .map(|existing| {
                key_cmp(
                    &(bounds_key.0, &bounds_key.1, bounds_key.2),
                    &(existing.0, &existing.1, existing.2),
                ) == Ordering::Greater
            })
            .unwrap_or(true)
        {
            high = Some(bounds_key);
        }
        min_sequence = min_sequence.min(key.history_sequence);
        max_sequence = max_sequence.max(key.history_sequence);
    }
    let low = low.ok_or_else(|| CandidateError::Corrupt("empty block bounds".into()))?;
    let high = high.ok_or_else(|| CandidateError::Corrupt("empty block bounds".into()))?;
    Ok(DirectoryRow {
        block_id,
        source_key,
        session_id: session_id.map(str::to_owned),
        access_domain: access_domain.to_owned(),
        grant_binding,
        low_observed: low.0,
        low_event_id: low.1,
        low_revision: low.2,
        high_observed: high.0,
        high_event_id: high.1,
        high_revision: high.2,
        min_sequence,
        max_sequence,
        record_count,
    })
}

fn directory_row_from_decoded(block: &DecodedCompactBlock) -> Result<DirectoryRow, CandidateError> {
    if block.entries.is_empty() || block.entries.len() > 128 {
        return Err(CandidateError::Corrupt(
            "decoded candidate block has invalid record count".into(),
        ));
    }
    let mut low: Option<(i64, String, i64)> = None;
    let mut high: Option<(i64, String, i64)> = None;
    let mut min_sequence = i64::MAX;
    let mut max_sequence = 0i64;
    for entry in &block.entries {
        let locator = &entry.locator;
        let key = (
            i64::try_from(locator.observed_at_unix_ns)
                .map_err(|_| CandidateError::Corrupt("entry timestamp overflow".into()))?,
            locator.event_id.clone(),
            i64::from(locator.revision),
        );
        if low
            .as_ref()
            .map(|existing| {
                key_cmp(
                    &(key.0, &key.1, key.2),
                    &(existing.0, &existing.1, existing.2),
                ) == Ordering::Less
            })
            .unwrap_or(true)
        {
            low = Some(key.clone());
        }
        if high
            .as_ref()
            .map(|existing| {
                key_cmp(
                    &(key.0, &key.1, key.2),
                    &(existing.0, &existing.1, existing.2),
                ) == Ordering::Greater
            })
            .unwrap_or(true)
        {
            high = Some(key);
        }
        let seq = i64::try_from(locator.history_sequence)
            .map_err(|_| CandidateError::Corrupt("entry sequence overflow".into()))?;
        min_sequence = min_sequence.min(seq);
        max_sequence = max_sequence.max(seq);
    }
    let low = low.ok_or_else(|| CandidateError::Corrupt("empty block bounds".into()))?;
    let high = high.ok_or_else(|| CandidateError::Corrupt("empty block bounds".into()))?;
    Ok(DirectoryRow {
        block_id: block.block_id,
        source_key: block.source_key,
        session_id: block.owner.session_id().map(str::to_owned),
        access_domain: block.owner.access_domain().to_owned(),
        grant_binding: block.grant_binding,
        low_observed: low.0,
        low_event_id: low.1,
        low_revision: low.2,
        high_observed: high.0,
        high_event_id: high.1,
        high_revision: high.2,
        min_sequence,
        max_sequence,
        record_count: block.record_count as i64,
    })
}

impl crate::archive_lab_telemetry_fixtures::TelemetryFixtureWriter for CandidateStore {
    fn fixture_cursor(&self, source: &str) -> Result<Option<String>, String> {
        CandidateStore::fixture_cursor(self, source)
    }

    fn admit_fixture_batch(
        &mut self,
        batch: &ObservationBatch,
        binding: &TelemetryBinding,
        payloads: &[TelemetryPayloadRecord],
        payload_grant: Option<&GrantHandle>,
    ) -> Result<(), String> {
        self.admit_telemetry_batch(batch, binding, payloads, payload_grant)
            .map(|_| ())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Key {
    observed: i64,
    event_id: String,
    revision: i64,
}

impl Key {
    fn cmp_key(&self, other: &Self) -> Ordering {
        self.observed
            .cmp(&other.observed)
            .then_with(|| self.event_id.as_bytes().cmp(other.event_id.as_bytes()))
            .then_with(|| self.revision.cmp(&other.revision))
    }
}

#[derive(Clone, Debug)]
enum Bound {
    None,
    BeforeTime(i64),
    ThroughTime(i64),
    BeforeKey(Key),
}

impl Bound {
    fn from_before(owner_source_id: &str, before: Option<&ObservationPosition>) -> Self {
        let Some(before) = before else {
            return Self::None;
        };
        let observed = i64::try_from(before.observed_at_unix_ns).expect("validated cursor time");
        match owner_source_id.as_bytes().cmp(before.harness_id.as_bytes()) {
            Ordering::Less => Self::ThroughTime(observed),
            Ordering::Equal => Self::BeforeKey(Key {
                observed,
                event_id: before.event_id.clone(),
                revision: i64::from(before.revision),
            }),
            Ordering::Greater => Self::BeforeTime(observed),
        }
    }

    fn accepts(&self, key: &Key) -> bool {
        match self {
            Self::None => true,
            Self::BeforeTime(time) => key.observed < *time,
            Self::ThroughTime(time) => key.observed <= *time,
            Self::BeforeKey(bound) => key.cmp_key(bound) == Ordering::Less,
        }
    }

    fn push_sql(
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
                params.push(Value::Integer(key.observed));
                params.push(Value::Text(key.event_id.clone()));
                params.push(Value::Integer(key.revision));
                Some(format!(
                    "({observed_column}, {event_column} COLLATE BINARY, {revision_column}) < (? COLLATE BINARY, ? COLLATE BINARY, ?)"
                ))
            }
        }
    }
}

#[derive(Clone, Debug)]
struct HotMeta {
    source_id: String,
    source_key: i64,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    event_id: String,
    revision: u32,
    observed: i64,
    history_sequence: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_digest: [u8; 32],
    payload: Vec<u8>,
}

impl HotMeta {
    fn key(&self) -> Key {
        Key {
            observed: self.observed,
            event_id: self.event_id.clone(),
            revision: i64::from(self.revision),
        }
    }
}

#[derive(Clone, Debug)]
struct BlockHead {
    source_id: String,
    source_key: i64,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    event_id: String,
    revision: u32,
    observed: i64,
    history_sequence: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_digest: [u8; 32],
    record_digest: [u8; 32],
    block_id: i64,
    record_ordinal: u8,
    envelope_bytes: Vec<u8>,
}

impl BlockHead {
    fn key(&self) -> Key {
        Key {
            observed: self.observed,
            event_id: self.event_id.clone(),
            revision: i64::from(self.revision),
        }
    }
}

#[derive(Clone, Debug)]
enum CandidatePayload {
    Hot(HotMeta),
    Block(BlockHead),
}

#[derive(Clone, Debug)]
struct CandidateItem {
    source_id: String,
    source_key: i64,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    event_id: String,
    revision: u32,
    observed: i64,
    history_sequence: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_digest: [u8; 32],
    payload: CandidatePayload,
}

impl CandidateItem {
    fn key(&self) -> Key {
        Key {
            observed: self.observed,
            event_id: self.event_id.clone(),
            revision: i64::from(self.revision),
        }
    }

    fn global_key(&self) -> (i64, Vec<u8>, Vec<u8>, u32) {
        (
            self.observed,
            self.source_id.as_bytes().to_vec(),
            self.event_id.as_bytes().to_vec(),
            self.revision,
        )
    }
}

struct BlockStream {
    #[allow(dead_code)]
    block_id: i64,
    entries: VecDeque<CompactEntry>,
    head: Option<BlockHead>,
}

struct OwnerStream {
    owner: EvidenceOwner,
    grant_handle: GrantHandle,
    source_key: i64,
    grant_binding: [u8; 32],
    kind_name: &'static str,
    bound: Bound,
    dir_cursor: Option<(Key, i64)>,
    dir_exhausted: bool,
    dir_buffer: VecDeque<DirectoryRow>,
    blocks: Vec<BlockStream>,
    hot_page: VecDeque<HotMeta>,
    hot_cursor: Option<Key>,
    hot_exhausted: bool,
    pending: Option<CandidateItem>,
}

fn charge(work: &mut RangeWork, maximum: usize) -> bool {
    if work.locator_work_units >= maximum {
        return false;
    }
    work.locator_work_units += 1;
    true
}

fn lease_is_active(
    connection: &Connection,
    owner: &EvidenceOwner,
) -> Result<(i64, [u8; 32], GrantHandle, &'static str), CandidateError> {
    type Row = (String, Vec<u8>, i64, Vec<u8>);
    let row: Option<Row> = connection
        .query_row(
            "SELECT kind, source_fingerprint, epoch, nonce
             FROM d10_grants WHERE access_domain = ?1 AND source_id = ?2",
            params![owner.access_domain(), owner.source_id()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((kind, fingerprint, epoch, nonce)) = row else {
        return Err(CandidateError::Denied(
            "authorized owner has no persisted grant".into(),
        ));
    };
    let fingerprint: [u8; 32] = fingerprint
        .try_into()
        .map_err(|_| CandidateError::Corrupt("grant fingerprint length".into()))?;
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| CandidateError::Corrupt("grant nonce length".into()))?;
    let kind = parse_grant_kind(&kind)?;
    let handle = GrantHandle {
        source_id: owner.source_id().to_owned(),
        session_id: owner.session_id().map(str::to_owned),
        kind,
        source_fingerprint: fingerprint,
        epoch,
        nonce,
    };
    let auth = archive_lab::authenticate_grant(connection, &handle)?;
    if auth.owner.source_id() != owner.source_id()
        || auth.owner.session_id() != owner.session_id()
        || auth.owner.access_domain() != owner.access_domain()
    {
        return Err(CandidateError::Denied(
            "authenticated grant owner differs from authorized owner".into(),
        ));
    }
    let kind_name = grant_observation_kind(kind)
        .ok_or_else(|| CandidateError::Denied("grant kind has no observation contract".into()))?;
    Ok((auth.source_key, auth.grant_binding, handle, kind_name))
}

fn map_d10(error: D10Error) -> CandidateError {
    match error {
        D10Error::GrantChanged => CandidateError::GrantChanged,
        D10Error::ScopeDenied => CandidateError::Denied("D10 scope denied".into()),
        other => CandidateError::D10(other),
    }
}

fn bound_condition(
    bound: &Bound,
    observed: &str,
    event_id: &str,
    revision: &str,
    params: &mut Vec<Value>,
) -> Option<String> {
    bound.push_sql(observed, event_id, revision, params)
}

fn fetch_directory_row(
    connection: &Connection,
    stream: &mut OwnerStream,
    snapshot: &RangeSnapshot,
    work: &mut RangeWork,
    max_locator: usize,
    max_directory_entries: usize,
) -> Result<(), CandidateError> {
    if !charge(work, max_locator) {
        return Err(CandidateError::BudgetIncomplete);
    }
    work.directory_probes += 1;
    let owner = &stream.owner;
    let mut params: Vec<Value> = vec![
        Value::Integer(stream.source_key),
        match owner.session_id() {
            Some(session) => Value::Text(session.to_owned()),
            None => Value::Null,
        },
        Value::Text(owner.access_domain().to_owned()),
        Value::Blob(stream.grant_binding.to_vec()),
        Value::Integer(snapshot.history_watermark),
    ];
    let mut sql = String::from(
        "SELECT block_id, source_key, session_id, access_domain, grant_binding,
                low_observed_at_unix_ns, low_event_id, low_revision,
                high_observed_at_unix_ns, high_event_id, high_revision,
                min_history_sequence, max_history_sequence, record_count
         FROM d14_directory
         WHERE source_key = ? AND session_id IS ? AND access_domain = ?
           AND grant_binding = ? AND min_history_sequence <= ?",
    );
    if let Some(condition) = bound_condition(
        &stream.bound,
        "low_observed_at_unix_ns",
        "low_event_id",
        "low_revision",
        &mut params,
    ) {
        sql.push_str(" AND ");
        sql.push_str(&condition);
    }
    if let Some((key, block_id)) = &stream.dir_cursor {
        params.push(Value::Integer(key.observed));
        params.push(Value::Text(key.event_id.clone()));
        params.push(Value::Integer(key.revision));
        params.push(Value::Integer(*block_id));
        sql.push_str(
            " AND (high_observed_at_unix_ns, high_event_id COLLATE BINARY, high_revision, block_id) < (? COLLATE BINARY, ? COLLATE BINARY, ?, ?)",
        );
    }
    sql.push_str(
        " ORDER BY high_observed_at_unix_ns DESC, high_event_id COLLATE BINARY DESC, high_revision DESC, block_id DESC LIMIT ?",
    );
    params.push(Value::Integer(DIR_CURSOR_PAGE));
    let row: Option<DirectoryRow> = {
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query_map(
            rusqlite::params_from_iter(params.iter()),
            directory_row_from_sql,
        )?;
        match rows.next() {
            Some(Ok(row)) => Some(row),
            Some(Err(error)) => return Err(error.into()),
            None => None,
        }
    };
    let Some(row) = row else {
        stream.dir_exhausted = true;
        return Ok(());
    };
    if work.directory_entries >= max_directory_entries {
        return Err(CandidateError::BudgetIncomplete);
    }
    if !charge(work, max_locator) {
        return Err(CandidateError::BudgetIncomplete);
    }
    work.directory_entries += 1;
    stream.dir_cursor = Some((
        Key {
            observed: row.high_observed,
            event_id: row.high_event_id.clone(),
            revision: row.high_revision,
        },
        row.block_id,
    ));
    stream.dir_buffer.push_back(row);
    Ok(())
}

fn fetch_hot_page(
    connection: &Connection,
    stream: &mut OwnerStream,
    snapshot: &RangeSnapshot,
    work: &mut RangeWork,
    max_locator: usize,
    max_candidates: usize,
) -> Result<(), CandidateError> {
    if !charge(work, max_locator) {
        return Err(CandidateError::BudgetIncomplete);
    }
    work.hot_probes += 1;
    let owner = &stream.owner;
    let source_key = stream.source_key;
    let binding = stream.grant_binding;
    if work.candidate_keys >= max_candidates {
        return Err(CandidateError::BudgetIncomplete);
    }
    let mut params: Vec<Value> = vec![
        Value::Integer(source_key),
        match owner.session_id() {
            Some(session) => Value::Text(session.to_owned()),
            None => Value::Null,
        },
        Value::Text(stream.kind_name.to_owned()),
    ];
    let mut sql = String::from(
        "SELECT event_id, revision, observed_at_unix_ns, history_sequence,
                worker_id, turn_id, operation_id, event_digest, payload
         FROM d14_hot_rows
         WHERE source_key = ? AND session_id IS ? AND kind_name = ?
           AND history_sequence <= ?",
    );
    params.push(Value::Integer(snapshot.history_watermark));
    if let Some(condition) = bound_condition(
        &stream.bound,
        "observed_at_unix_ns",
        "event_id",
        "revision",
        &mut params,
    ) {
        sql.push_str(" AND ");
        sql.push_str(&condition);
    }
    if let Some(cursor) = &stream.hot_cursor {
        params.push(Value::Integer(cursor.observed));
        params.push(Value::Text(cursor.event_id.clone()));
        params.push(Value::Integer(cursor.revision));
        sql.push_str(
            " AND (observed_at_unix_ns, event_id COLLATE BINARY, revision) < (? COLLATE BINARY, ? COLLATE BINARY, ?)",
        );
    }
    sql.push_str(
        " ORDER BY observed_at_unix_ns DESC, event_id COLLATE BINARY DESC, revision DESC LIMIT ?",
    );
    params.push(Value::Integer(HOT_QUERY_PAGE));
    type HotRow = (
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Vec<u8>,
        Vec<u8>,
    );
    let rows: Vec<HotRow> = {
        let mut statement = connection.prepare(&sql)?;
        let mapped = statement.query_map(rusqlite::params_from_iter(params.iter()), |row| {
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
        })?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        rows
    };
    if rows.is_empty() {
        stream.hot_exhausted = true;
        return Ok(());
    }
    let mut last_key = None;
    for (
        event_id,
        revision,
        observed_at,
        sequence,
        worker_id,
        turn_id,
        operation_id,
        digest,
        payload,
    ) in rows
    {
        if !charge(work, max_locator) {
            return Err(CandidateError::BudgetIncomplete);
        }
        work.hot_rows += 1;
        let event_digest: [u8; 32] = digest
            .as_slice()
            .try_into()
            .map_err(|_| CandidateError::Corrupt("hot digest length".into()))?;
        let meta = HotMeta {
            source_id: owner.source_id().to_owned(),
            source_key,
            session_id: owner.session_id().map(str::to_owned),
            access_domain: owner.access_domain().to_owned(),
            grant_binding: binding,
            event_id,
            revision: u32::try_from(revision)
                .map_err(|_| CandidateError::Corrupt("hot revision range".into()))?,
            observed: observed_at,
            history_sequence: u64::try_from(sequence)
                .map_err(|_| CandidateError::Corrupt("hot sequence range".into()))?,
            worker_id,
            turn_id,
            operation_id,
            event_digest,
            payload,
        };
        last_key = Some(meta.key());
        stream.hot_page.push_back(meta);
    }
    stream.hot_cursor = last_key;
    if stream.hot_page.len() < HOT_QUERY_PAGE as usize {
        stream.hot_exhausted = true;
    }
    Ok(())
}

fn load_directory_block(
    connection: &Connection,
    stream: &mut OwnerStream,
    row: DirectoryRow,
    budgets: &RangeReadBudgets,
    work: &mut RangeWork,
    max_locator: usize,
) -> Result<(), CandidateError> {
    if work.block_reads >= budgets.max_block_reads {
        return Err(CandidateError::BudgetIncomplete);
    }
    if work.decoded_records + row.record_count as usize > budgets.max_decoded_records {
        return Err(CandidateError::BudgetIncomplete);
    }
    if !charge(work, max_locator) {
        return Err(CandidateError::BudgetIncomplete);
    }
    work.block_metadata_probes += 1;
    if stream.blocks.len() >= budgets.max_overlap_blocks {
        return Err(CandidateError::BudgetIncomplete);
    }
    let after = if row.block_id > 1 {
        Some(row.block_id - 1)
    } else {
        None
    };
    let page = archive_lab::bounded_block_iterator(connection, &stream.grant_handle, after, 1)
        .map_err(map_d10)?;
    let block = page
        .blocks
        .into_iter()
        .find(|block| block.block_id == row.block_id)
        .ok_or_else(|| {
            CandidateError::Corrupt(format!(
                "directory block {} missing from D10 iterator",
                row.block_id
            ))
        })?;
    work.block_reads += 1;
    work.decoded_records += block.record_count;
    work.decoded_bytes += block.uncompressed_len;
    if work.decoded_bytes > budgets.max_decoded_bytes {
        return Err(CandidateError::BudgetIncomplete);
    }
    let expected_row = directory_row_from_decoded(&block)?;
    if expected_row != row {
        return Err(CandidateError::Corrupt(format!(
            "compact block {} disagrees with its directory row",
            row.block_id
        )));
    }
    let mut entries = block.entries;
    entries.sort_by(|left, right| {
        let left_key = (
            left.locator.observed_at_unix_ns,
            left.locator.event_id.as_bytes(),
            left.locator.revision,
        );
        let right_key = (
            right.locator.observed_at_unix_ns,
            right.locator.event_id.as_bytes(),
            right.locator.revision,
        );
        right_key.cmp(&left_key)
    });
    stream.blocks.push(BlockStream {
        block_id: row.block_id,
        entries: entries.into(),
        head: None,
    });
    Ok(())
}

fn advance_block_head(
    stream: &mut OwnerStream,
    block_index: usize,
    snapshot: &RangeSnapshot,
    work: &mut RangeWork,
    max_locator: usize,
) -> Result<bool, CandidateError> {
    let owner = &stream.owner;
    loop {
        let block = &mut stream.blocks[block_index];
        if block.head.is_some() {
            return Ok(false);
        }
        let Some(entry) = block.entries.pop_front() else {
            return Ok(true);
        };
        if !charge(work, max_locator) {
            return Err(CandidateError::BudgetIncomplete);
        }
        work.block_head_entries += 1;
        let locator = &entry.locator;
        if locator.source_key != stream.source_key
            || locator.session_id.as_deref() != owner.session_id()
        {
            return Err(CandidateError::Corrupt(
                "compact block entry owner disagrees with stream owner".into(),
            ));
        }
        let observed = i64::try_from(locator.observed_at_unix_ns)
            .map_err(|_| CandidateError::Corrupt("block timestamp overflow".into()))?;
        let sequence = i64::try_from(locator.history_sequence)
            .map_err(|_| CandidateError::Corrupt("block sequence overflow".into()))?;
        let key = Key {
            observed,
            event_id: locator.event_id.clone(),
            revision: i64::from(locator.revision),
        };
        if sequence > snapshot.history_watermark || !stream.bound.accepts(&key) {
            continue;
        }
        let LocatorState::Archive {
            block_id,
            record_ordinal,
            record_digest,
        } = locator.state
        else {
            return Err(CandidateError::Corrupt(
                "compact block entry is not archived".into(),
            ));
        };
        if block_id != block.block_id {
            return Err(CandidateError::Corrupt(
                "compact block entry block_id mismatch".into(),
            ));
        }
        block.head = Some(BlockHead {
            source_id: owner.source_id().to_owned(),
            source_key: locator.source_key,
            session_id: locator.session_id.clone(),
            access_domain: owner.access_domain().to_owned(),
            grant_binding: stream.grant_binding,
            event_id: locator.event_id.clone(),
            revision: locator.revision,
            observed,
            history_sequence: locator.history_sequence,
            worker_id: locator.worker_id.clone(),
            turn_id: locator.turn_id.clone(),
            operation_id: locator.operation_id.clone(),
            event_digest: locator.event_digest,
            record_digest,
            block_id,
            record_ordinal,
            envelope_bytes: entry.envelope_bytes.clone(),
        });
        return Ok(false);
    }
}

fn best_key(stream: &OwnerStream) -> Option<Key> {
    let mut best = stream.hot_page.front().map(HotMeta::key);
    for block in &stream.blocks {
        if let Some(head) = &block.head {
            let key = head.key();
            best = match best {
                None => Some(key),
                Some(existing) if key.cmp_key(&existing) == Ordering::Greater => Some(key),
                Some(existing) => Some(existing),
            };
        }
    }
    best
}

fn prepare_owner(
    connection: &Connection,
    stream: &mut OwnerStream,
    snapshot: &RangeSnapshot,
    budgets: &RangeReadBudgets,
    work: &mut RangeWork,
    max_locator: usize,
    has_hot: bool,
) -> Result<(), CandidateError> {
    if stream.pending.is_some() {
        return Ok(());
    }
    loop {
        if has_hot && !stream.hot_exhausted && stream.hot_page.is_empty() {
            fetch_hot_page(
                connection,
                stream,
                snapshot,
                work,
                max_locator,
                budgets.max_candidate_keys,
            )?;
        }
        let mut index = 0usize;
        while index < stream.blocks.len() {
            let exhausted = advance_block_head(stream, index, snapshot, work, max_locator)?;
            if exhausted {
                stream.blocks.remove(index);
            } else {
                index += 1;
            }
        }
        let current_best = best_key(stream);
        let hot_key = stream.hot_page.front().map(HotMeta::key);
        let mut duplicate_block_key = false;
        let mut duplicate_hot_key = false;
        for (left_index, left) in stream.blocks.iter().enumerate() {
            let Some(left_head) = left.head.as_ref() else {
                continue;
            };
            let left_key = left_head.key();
            if hot_key.as_ref() == Some(&left_key) {
                duplicate_hot_key = true;
            }
            for right in stream.blocks.iter().skip(left_index + 1) {
                if right
                    .head
                    .as_ref()
                    .is_some_and(|right_head| right_head.key() == left_key)
                {
                    duplicate_block_key = true;
                }
            }
        }
        if duplicate_block_key {
            return Err(CandidateError::Corrupt(
                "duplicate block head key within owner".into(),
            ));
        }
        if duplicate_hot_key {
            return Err(CandidateError::Corrupt(
                "duplicate candidate key across hot and block heads".into(),
            ));
        }
        if stream.dir_buffer.is_empty() && !stream.dir_exhausted {
            fetch_directory_row(
                connection,
                stream,
                snapshot,
                work,
                max_locator,
                budgets.max_directory_entries,
            )?;
        }
        let next_dir_high = stream.dir_buffer.front().map(|row| Key {
            observed: row.high_observed,
            event_id: row.high_event_id.clone(),
            revision: row.high_revision,
        });
        let need_load = match (&next_dir_high, &current_best) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(next), Some(best)) => next.cmp_key(best) != Ordering::Less,
        };
        if need_load {
            let row = stream
                .dir_buffer
                .pop_front()
                .ok_or_else(|| CandidateError::Corrupt("directory buffer missing row".into()))?;
            load_directory_block(connection, stream, row, budgets, work, max_locator)?;
            continue;
        }
        let Some(key) = current_best else {
            stream.pending = None;
            return Ok(());
        };
        if let Some(hot) = stream.hot_page.pop_front_if(|hot| hot.key() == key) {
            stream.pending = Some(CandidateItem {
                source_id: hot.source_id.clone(),
                source_key: hot.source_key,
                session_id: hot.session_id.clone(),
                access_domain: hot.access_domain.clone(),
                grant_binding: hot.grant_binding,
                event_id: hot.event_id.clone(),
                revision: hot.revision,
                observed: hot.observed,
                history_sequence: hot.history_sequence,
                worker_id: hot.worker_id.clone(),
                turn_id: hot.turn_id.clone(),
                operation_id: hot.operation_id.clone(),
                event_digest: hot.event_digest,
                payload: CandidatePayload::Hot(hot),
            });
            return Ok(());
        }
        let mut found = None;
        for block in &mut stream.blocks {
            if let Some(head) = &block.head
                && head.key() == key
            {
                let head = block.head.take().expect("block head exists");
                found = Some(CandidateItem {
                    source_id: head.source_id.clone(),
                    source_key: head.source_key,
                    session_id: head.session_id.clone(),
                    access_domain: head.access_domain.clone(),
                    grant_binding: head.grant_binding,
                    event_id: head.event_id.clone(),
                    revision: head.revision,
                    observed: head.observed,
                    history_sequence: head.history_sequence,
                    worker_id: head.worker_id.clone(),
                    turn_id: head.turn_id.clone(),
                    operation_id: head.operation_id.clone(),
                    event_digest: head.event_digest,
                    payload: CandidatePayload::Block(head),
                });
                break;
            }
        }
        let Some(item) = found else {
            return Err(CandidateError::Corrupt(
                "selected candidate head missing".into(),
            ));
        };
        stream.pending = Some(item);
        return Ok(());
    }
}

fn item_observation(item: &CandidateItem) -> Result<Observation, CandidateError> {
    let stored = match &item.payload {
        CandidatePayload::Hot(meta) => {
            if sha256(&meta.payload) != item.event_digest {
                return Err(CandidateError::Corrupt(
                    "hot row digest mismatch during read".into(),
                ));
            }
            let stored: StoredObservation = serde_json::from_slice(&meta.payload)?;
            stored
        }
        CandidatePayload::Block(head) => {
            let envelope = EvidenceEnvelopeV4::decode(&head.envelope_bytes)
                .map_err(|_| CandidateError::Corrupt("block envelope decode failed".into()))?;
            if envelope.event_id != item.event_id
                || envelope.revision != item.revision
                || envelope.observed_at_unix_ns
                    != u64::try_from(item.observed).map_err(|_| {
                        CandidateError::Corrupt("candidate observed timestamp negative".into())
                    })?
                || envelope.worker_id != item.worker_id
                || envelope.turn_id != item.turn_id
                || envelope.operation_id != item.operation_id
                || envelope.event_digest != item.event_digest
                || sha256(&envelope.payload) != item.event_digest
                || sha256(&head.envelope_bytes) != head.record_digest
            {
                return Err(CandidateError::Corrupt(
                    "block envelope metadata or digest mismatch".into(),
                ));
            }
            let stored: StoredObservation = serde_json::from_slice(&envelope.payload)?;
            stored
        }
    };
    if stored.event_id != item.event_id
        || stored.revision != item.revision
        || stored.observed_at_unix_ns
            != u64::try_from(item.observed)
                .map_err(|_| CandidateError::Corrupt("observed timestamp negative".into()))?
        || stored.identity.session_id != item.session_id
        || stored.identity.worker_id != item.worker_id
        || stored.identity.turn_id != item.turn_id
        || stored.identity.operation_id != item.operation_id
    {
        return Err(CandidateError::Corrupt(
            "stored observation identity disagrees with locator metadata".into(),
        ));
    }
    let scope = match stored.identity.scope {
        StoredScope::Session => ObservationScope::Session,
        StoredScope::Source => ObservationScope::Source,
    };
    if (scope == ObservationScope::Session) != item.session_id.is_some() {
        return Err(CandidateError::Corrupt(
            "stored observation scope disagrees with session".into(),
        ));
    }
    Ok(Observation {
        harness_id: ExtensionId::parse(item.source_id.clone())
            .map_err(|_| CandidateError::Corrupt("candidate source id invalid".into()))?,
        event_id: item.event_id.clone(),
        revision: item.revision,
        identity: ObservationIdentity {
            scope,
            session_id: item.session_id.clone(),
            worker_id: item.worker_id.clone(),
            turn_id: item.turn_id.clone(),
            operation_id: item.operation_id.clone(),
        },
        observed_at_unix_ns: u64::try_from(item.observed)
            .map_err(|_| CandidateError::Corrupt("observed timestamp negative".into()))?,
        kind: serde_json::from_value(serde_json::to_value(&stored.kind)?)
            .map_err(|_| CandidateError::Corrupt("stored observation kind invalid".into()))?,
    })
}

struct CandidateQueryEngine<'a> {
    query: &'a RangeHistoryQuery<'a>,
    snapshot: &'a RangeSnapshot,
    budgets: RangeReadBudgets,
    work: RangeWork,
    observations: Vec<Observation>,
    last_processed: Option<ObservationPosition>,
    budget_incomplete: bool,
    latest_cache: BTreeMap<(i64, String), u32>,
    has_hot: bool,
}

impl<'a> CandidateQueryEngine<'a> {
    fn latest_visible_revision(
        &mut self,
        connection: &Connection,
        source_key: i64,
        event_id: &str,
    ) -> Result<u32, CandidateError> {
        let cache_key = (source_key, event_id.to_owned());
        if let Some(revision) = self.latest_cache.get(&cache_key) {
            return Ok(*revision);
        }
        if !charge(&mut self.work, self.budgets.max_locator_work_units) {
            self.budget_incomplete = true;
            return Err(CandidateError::BudgetIncomplete);
        }
        self.work.latest_revision_probes += 1;
        let max_rows = self.budgets.max_latest_revision_rows;
        if max_rows == 0 {
            self.budget_incomplete = true;
            return Err(CandidateError::BudgetIncomplete);
        }
        let limit = max_rows
            .checked_add(1)
            .ok_or_else(|| CandidateError::Invalid("latest revision budget overflow".into()))?;
        let rows: Vec<(i64, i64)> = {
            let mut statement = connection.prepare(
                "SELECT revision, history_sequence FROM d14_event_revisions
                 WHERE source_key = ?1 AND event_id = ?2
                 ORDER BY revision DESC LIMIT ?3",
            )?;
            let mapped = statement.query_map(
                params![
                    source_key,
                    event_id,
                    i64::try_from(limit)
                        .map_err(|_| CandidateError::Invalid("latest limit overflow".into()))?
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        let watermark = self.snapshot.history_watermark as u64;
        for (index, (revision, sequence)) in rows.iter().enumerate() {
            if !charge(&mut self.work, self.budgets.max_locator_work_units) {
                self.budget_incomplete = true;
                return Err(CandidateError::BudgetIncomplete);
            }
            self.work.latest_revision_rows += 1;
            if *sequence <= 0 || *revision <= 0 || *revision > i64::from(u32::MAX) {
                return Err(CandidateError::Corrupt(
                    "revision index row is invalid".into(),
                ));
            }
            if index >= max_rows {
                self.budget_incomplete = true;
                return Err(CandidateError::BudgetIncomplete);
            }
            if *sequence as u64 <= watermark {
                let revision = *revision as u32;
                self.latest_cache.insert(cache_key, revision);
                return Ok(revision);
            }
        }
        if rows.len() > max_rows {
            self.budget_incomplete = true;
            return Err(CandidateError::BudgetIncomplete);
        }
        self.latest_cache.insert(cache_key, 0);
        Ok(0)
    }

    fn run<F>(
        &mut self,
        connection: &Connection,
        streams: &mut [OwnerStream],
        project: &mut F,
    ) -> Result<(), CandidateError>
    where
        F: FnMut(&Observation) -> bool,
    {
        loop {
            if self.observations.len() > self.query.limit {
                break;
            }
            for stream in streams.iter_mut() {
                prepare_owner(
                    connection,
                    stream,
                    self.snapshot,
                    &self.budgets,
                    &mut self.work,
                    self.budgets.max_locator_work_units,
                    self.has_hot,
                )?;
            }
            let mut best_index = None;
            let mut best_key: Option<(i64, Vec<u8>, Vec<u8>, u32)> = None;
            for (index, stream) in streams.iter().enumerate() {
                let Some(item) = stream.pending.as_ref() else {
                    continue;
                };
                let key = item.global_key();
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
                            return Err(CandidateError::Corrupt(
                                "duplicate global candidate key across streams".into(),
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
                return Err(CandidateError::BudgetIncomplete);
            }
            let item = streams[index]
                .pending
                .take()
                .ok_or_else(|| CandidateError::Corrupt("pending candidate missing".into()))?;
            self.work.candidate_keys += 1;
            if item.history_sequence as i64 > self.snapshot.history_watermark {
                return Err(CandidateError::Corrupt(
                    "candidate visible record exceeds snapshot watermark".into(),
                ));
            }
            let worker_matches = match self.query.worker_filter {
                None => true,
                Some(None) => item.worker_id.is_none(),
                Some(Some(worker)) => item.worker_id.as_deref() == Some(worker),
            };
            let turn_matches = match self.query.turn_id {
                None => true,
                Some(turn) => item.turn_id.as_deref() == Some(turn),
            };
            let position = ObservationPosition {
                observed_at_unix_ns: u64::try_from(item.observed)
                    .map_err(|_| CandidateError::Corrupt("candidate timestamp negative".into()))?,
                harness_id: item.source_id.clone(),
                event_id: item.event_id.clone(),
                revision: item.revision,
                snapshot_id: self.snapshot.snapshot_id,
            };
            if self.query.latest_revision_only {
                let latest =
                    self.latest_visible_revision(connection, item.source_key, &item.event_id)?;
                if item.revision > 0 && latest < item.revision {
                    return Err(CandidateError::Corrupt(
                        "visible candidate revision is missing from revision index".into(),
                    ));
                }
                if item.revision != latest {
                    self.last_processed = Some(position);
                    continue;
                }
            }
            if !worker_matches || !turn_matches {
                self.last_processed = Some(position);
                continue;
            }
            let observation = item_observation(&item)?;
            self.last_processed = Some(position);
            if project(&observation) {
                self.observations.push(observation);
            }
        }
        Ok(())
    }
}

pub(crate) fn query_candidate<F>(
    connection: &Connection,
    query: &RangeHistoryQuery<'_>,
    snapshot: RangeSnapshot,
    mut project: F,
) -> Result<RangeHistoryResult, D11Error>
where
    F: FnMut(&Observation) -> bool,
{
    // Validation equivalent to the D11/D13 bounded read contract.
    if query.limit == 0 {
        return Err(D11Error::Invalid("candidate query limit is zero"));
    }
    if query.authorized_owners.len() > MAX_AUTHORIZED_OWNERS {
        return Err(D11Error::Invalid(
            "candidate authorized owner count exceeds bound",
        ));
    }
    if query.budgets.max_locator_work_units == 0
        || query.budgets.max_vm_steps == 0
        || query.budgets.max_pager_page_acquisitions == 0
        || query.budgets.max_candidate_keys == 0
        || query.budgets.max_directory_entries == 0
        || query.budgets.max_decoded_records == 0
        || query.budgets.max_decoded_bytes == 0
        || query.budgets.max_block_reads == 0
        || query.budgets.max_latest_revision_rows == 0
    {
        return Err(D11Error::Invalid("candidate read budget is zero"));
    }
    if let Some(before) = query.before {
        if before.observed_at_unix_ns > i64::MAX as u64
            || before.snapshot_id != snapshot.snapshot_id
        {
            return Err(D11Error::Invalid("candidate cursor is invalid"));
        }
        if let Some(source) = query.source_id
            && before.harness_id != source
        {
            return Err(D11Error::Invalid("candidate cursor source mismatch"));
        }
        if !query
            .authorized_owners
            .iter()
            .any(|owner| owner.source_id() == before.harness_id)
        {
            return Err(D11Error::Invalid(
                "candidate cursor source outside authorized owners",
            ));
        }
    }
    let pager_scope =
        PagerPageScope::start(connection).map_err(|error| D11Error::Metrics(error.to_string()))?;
    let vm_scope = StatementVmScope::start(connection)
        .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let _budget = StatementVmBudget::new(&vm_scope, query.budgets.max_vm_steps);
    let progress_guard =
        PagerProgressGuard::install(connection, query.budgets.max_pager_page_acquisitions)
            .map_err(|error| D11Error::Metrics(error.to_string()))?;
    let mut engine = CandidateQueryEngine {
        query,
        snapshot: &snapshot,
        budgets: query.budgets.clone(),
        work: RangeWork::default(),
        observations: Vec::new(),
        last_processed: None,
        budget_incomplete: false,
        latest_cache: BTreeMap::new(),
        has_hot: false,
    };
    let run_result: Result<(), D11Error> = (|| {
        let coverage_watermark: Option<i64> = connection
            .query_row(
                "SELECT history_watermark FROM d14_meta WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(D11Error::Sqlite)?;
        let coverage_watermark =
            coverage_watermark.ok_or(D11Error::Corrupt("candidate meta missing"))?;
        if snapshot.history_watermark < 0 || snapshot.history_watermark > coverage_watermark {
            return Err(D11Error::SnapshotNotCovered(
                "candidate snapshot exceeds meta watermark",
            ));
        }
        let has_hot = connection
            .query_row(
                "SELECT hot_row_count > 0 FROM d14_meta WHERE singleton = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(D11Error::Sqlite)?
            .unwrap_or(0)
            != 0;
        engine.has_hot = has_hot;
        let mut owners = BTreeSet::new();
        for owner in query.authorized_owners {
            if let Some(source) = query.source_id
                && owner.source_id() != source
            {
                continue;
            }
            if let Some(session) = query.session_id
                && owner.session_id() != Some(session)
            {
                continue;
            }
            owners.insert(owner.clone());
        }
        if owners.is_empty() {
            return Ok(());
        }
        let mut streams = Vec::new();
        for owner in owners {
            let (source_key, binding, grant_handle, kind_name) =
                lease_is_active(connection, &owner).map_err(D11Error::from)?;
            if !charge(&mut engine.work, query.budgets.max_locator_work_units) {
                engine.budget_incomplete = true;
                break;
            }
            engine.work.revalidation_probes += 1;
            streams.push(OwnerStream {
                owner: owner.clone(),
                grant_handle,
                source_key,
                grant_binding: binding,
                kind_name,
                bound: Bound::from_before(owner.source_id(), query.before),
                dir_cursor: None,
                dir_exhausted: false,
                dir_buffer: VecDeque::new(),
                blocks: Vec::new(),
                hot_page: VecDeque::new(),
                hot_cursor: None,
                hot_exhausted: !has_hot,
                pending: None,
            });
        }
        engine
            .run(connection, &mut streams, &mut project)
            .map_err(D11Error::from)?;
        Ok(())
    })();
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
                "candidate bounded read stopped before advancing a cursor",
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
mod d08r_integrity_tests {
    use super::{
        ArchivedObservationIndex, CandidateError, CandidateLocatorMapKeyRow,
        record_archived_observation,
    };
    use std::collections::BTreeSet;

    #[test]
    fn v2_d08r_integrity_rejects_duplicate_exact_key_across_blocks() {
        let mut archived_exact_keys = BTreeSet::new();
        let mut archived_observations = ArchivedObservationIndex::new();
        let first = CandidateLocatorMapKeyRow {
            source_key: 7,
            block_id: 100,
            event_id: "same-event".into(),
            revision: 1,
            event_digest: [1; 32],
            record_digest: [2; 32],
            record_ordinal: 0,
            observed_at_unix_ns: 1_000,
            history_sequence: 40,
        };
        let second = CandidateLocatorMapKeyRow {
            block_id: 101,
            history_sequence: 41,
            ..first.clone()
        };
        record_archived_observation(&mut archived_exact_keys, &mut archived_observations, &first)
            .expect("first archived exact key");

        let error = record_archived_observation(
            &mut archived_exact_keys,
            &mut archived_observations,
            &second,
        )
        .expect_err("same source/event/revision across blocks must fail closed");
        assert!(matches!(
            error,
            CandidateError::Corrupt(message)
                if message == "duplicate archived exact key across locator maps"
        ));
    }
}
