//! D10 test-only prototype: compact exact replay keys and compressed locator
//! metadata inside independently decodable, versioned, owner/grant-scoped
//! evidence blocks.
//!
//! This module is compiled only under `cfg(test)`. It does not change any V4/V5
//! production contract, schema, permission, migration, or live-path wiring.
//! Its SQLite databases are isolated prototype fixtures, and its byte reports
//! are diagnostic measurements only: they are explicitly **not** an archive
//! gate pass.

#![allow(dead_code)]

use crate::content_grant::{ContentGrantScope, ContentKind, MetadataGrantKind, MetadataGrantScope};
use crate::evidence_blocks::EvidenceOwner;
use crate::evidence_codec::{
    self, MAX_BLOCK_COMPRESSED_BYTES, MAX_BLOCK_RECORDS, MAX_BLOCK_UNCOMPRESSED_BYTES,
};
use crate::evidence_envelope::EvidenceEnvelopeV4;
use crate::evidence_locator::{LocatorState, ObservationLocator};
use crate::replay_index;
use crate::{ObservationKind, StoredObservation, StoredScope};
use agenturm_kernel::ExtensionId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const SEED: u32 = 35_035;
const BASE_TIME_NS: u64 = 1_700_000_000_000_000_000;
const SOURCES: [&str; 2] = ["fixture.storage-a", "fixture.storage-b"];
const TOOL_RECORDS_PER_SOURCE: usize = 10_000;
const TOOL_SESSIONS_PER_SOURCE: usize = 100;
const ADMISSION_BATCH_RECORDS: usize = 256;
const ARCHIVED_AT_UNIX_NS: u64 = BASE_TIME_NS + 1_000_000;
const TOOL_HEAVY_A01_SHA256: &str =
    "dcc4c3f5c2007dc2bcb97f2fcc932023d751c0092ddbf691a64cc09df58c1f37";

const COMPACT_MAGIC: [u8; 8] = *b"AGURMD10";
const COMPACT_VERSION: u8 = 1;
const COMPACT_CODEC: u8 = 1;
const COMPACT_META_MAGIC: [u8; 8] = *b"AGURMETA";
const COMPACT_META_VERSION: u16 = 1;
const COMPACT_FIXED_HEADER_BYTES: usize = 88;
const COMPACT_MAX_VAR_HEADER_BYTES: usize = 1024;
const COMPACT_MAX_HEADER_BYTES: usize = COMPACT_FIXED_HEADER_BYTES + COMPACT_MAX_VAR_HEADER_BYTES;
const COMPACT_MAX_FRAME_BYTES: usize = COMPACT_MAX_HEADER_BYTES + MAX_BLOCK_COMPRESSED_BYTES;
const COMPACT_MAX_RECORDS: usize = MAX_BLOCK_RECORDS;
const COMPACT_MAX_UNCOMPRESSED_BYTES: usize = MAX_BLOCK_UNCOMPRESSED_BYTES;
const COMPACT_MAX_COMPRESSED_BYTES: usize = MAX_BLOCK_COMPRESSED_BYTES;
const COMPACT_ZSTD_LEVEL: i32 = 3;
const COMPACT_ZSTD_WINDOW_LOG_MAX: u32 = 18;
const COMPACT_MAX_ZSTD_WINDOW_BYTES: usize = 1 << COMPACT_ZSTD_WINDOW_LOG_MAX;
const MAX_SOURCE_BYTES: usize = 96;
const MAX_SESSION_BYTES: usize = 512;
const MAX_ACCESS_DOMAIN_BYTES: usize = 128;
const MAX_EVENT_ID_BYTES: usize = 256;
const MAX_IDENTITY_BYTES: usize = 512;
const MAX_BLOCK_ITERATOR_LIMIT: usize = 8;
const MAX_EXACT_LOOKUP_SCAN_BLOCKS: usize = 256;
const FLAG_INLINE_REPLAY: u8 = 1;
const FLAG_EXTERNAL_INLINE_REPLAY: u8 = 2;
const LOCATOR_MAP_MAGIC: [u8; 8] = *b"AGURMIDX";
const LOCATOR_MAP_VERSION: u8 = 1;
const LOCATOR_MAP_MAX_FRAME_BYTES: usize = 48 * 1024;
const LOCATOR_MAP_DIGEST_DOMAIN: &[u8] = b"agenturm-d14-locator-map/1\0";

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const LEGACY_ZSTD_MAGICS: [[u8; 4]; 8] = [
    [0xfd, 0x2f, 0xb5, 0x1e],
    [0x1e, 0xb5, 0x2f, 0xfd],
    [0x22, 0xb5, 0x2f, 0xfd],
    [0x23, 0xb5, 0x2f, 0xfd],
    [0x24, 0xb5, 0x2f, 0xfd],
    [0x25, 0xb5, 0x2f, 0xfd],
    [0x26, 0xb5, 0x2f, 0xfd],
    [0x27, 0xb5, 0x2f, 0xfd],
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Arm {
    Original,
    LookupOnly,
    InlineReplay,
    InlineReplayTimeIndex,
    ExternalInlineReplay,
}

impl Arm {
    fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::LookupOnly => "lookup-only",
            Self::InlineReplay => "inline-replay",
            Self::InlineReplayTimeIndex => "inline-replay-time-index",
            Self::ExternalInlineReplay => "external-inline-replay",
        }
    }

    fn is_compact(self) -> bool {
        !matches!(self, Self::Original)
    }

    fn has_inline_replay(self) -> bool {
        matches!(self, Self::InlineReplay | Self::InlineReplayTimeIndex)
    }

    fn has_external_locator_map(self) -> bool {
        matches!(self, Self::ExternalInlineReplay)
    }

    fn compact_flag(self) -> u8 {
        if self.has_inline_replay() {
            FLAG_INLINE_REPLAY
        } else if self.has_external_locator_map() {
            FLAG_EXTERNAL_INLINE_REPLAY
        } else {
            0
        }
    }

    fn has_time_index(self) -> bool {
        matches!(self, Self::InlineReplayTimeIndex)
    }

    fn has_external_lookup(self) -> bool {
        matches!(self, Self::LookupOnly)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum D10Error {
    InvalidInput(&'static str),
    Serialization(String),
    Sqlite(String),
    Codec(String),
    Envelope(&'static str),
    Replay(String),
    SchemaMismatch,
    GrantChanged,
    ScopeDenied,
    BlockNotFound,
    KeyNotFound,
    NotArchived,
    KeyConflict,
    ExternalBytesConflict,
    DuplicateInBatch,
    PartialReplay,
    TooManyRecords { count: usize, limit: usize },
    BlockTooLarge { bytes: usize, limit: usize },
    InvalidSlot,
    Corrupt(&'static str),
    ChecksumMismatch,
    CompressionFailed,
    TrailingData,
    Truncated,
    InvalidLimit(&'static str),
    ScanLimitExceeded,
    DecodeBudgetExceeded,
    Unimplemented(&'static str),
}

impl Display for D10Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "invalid D10 prototype input: {message}"),
            Self::Serialization(message) => write!(f, "D10 serialization failed: {message}"),
            Self::Sqlite(message) => write!(f, "D10 SQLite error: {message}"),
            Self::Codec(message) => write!(f, "D10 evidence codec error: {message}"),
            Self::Envelope(message) => write!(f, "D10 envelope error: {message}"),
            Self::Replay(message) => write!(f, "D10 replay index error: {message}"),
            Self::SchemaMismatch => f.write_str("D10 prototype schema mismatch"),
            Self::GrantChanged => f.write_str("D10 persisted grant changed or is not enabled"),
            Self::ScopeDenied => f.write_str("D10 owner/access-domain/grant scope mismatch"),
            Self::BlockNotFound => f.write_str("D10 compact block not found"),
            Self::KeyNotFound => f.write_str("D10 exact lookup key not found"),
            Self::NotArchived => f.write_str("D10 locator is not archived in a compact block"),
            Self::KeyConflict => {
                f.write_str("D10 exact (source,event,revision) key conflicts with stored digest")
            }
            Self::ExternalBytesConflict => {
                f.write_str("D10 (source,external event bytes,revision) uniqueness conflict")
            }
            Self::DuplicateInBatch => f.write_str("D10 batch contains a duplicate exact key"),
            Self::PartialReplay => {
                f.write_str("D10 block mixes replayed and new keys; insertion is all-or-nothing")
            }
            Self::TooManyRecords { count, limit } => {
                write!(f, "D10 block has {count} records; cap is {limit}")
            }
            Self::BlockTooLarge { bytes, limit } => {
                write!(
                    f,
                    "D10 combined decoded metadata+records is {bytes} bytes; cap is {limit}"
                )
            }
            Self::InvalidSlot => f.write_str("D10 block record ordinal/slot is not sequential"),
            Self::Corrupt(reason) => write!(f, "D10 prototype block is corrupt: {reason}"),
            Self::ChecksumMismatch => f.write_str("D10 block checksum mismatch"),
            Self::CompressionFailed => f.write_str("D10 Zstd compression failed"),
            Self::TrailingData => f.write_str("D10 frame has trailing data"),
            Self::Truncated => f.write_str("D10 frame is truncated"),
            Self::InvalidLimit(message) => write!(f, "D10 bound is invalid: {message}"),
            Self::ScanLimitExceeded => {
                f.write_str("D10 exact lookup exceeded the bounded inline scan limit")
            }
            Self::DecodeBudgetExceeded => f.write_str("D10 remaining decode budget exceeded"),
            Self::Unimplemented(what) => write!(f, "D10 prototype not implemented: {what}"),
        }
    }
}

impl std::error::Error for D10Error {}

impl From<rusqlite::Error> for D10Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error.to_string())
    }
}

impl From<serde_json::Error> for D10Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error.to_string())
    }
}

impl From<evidence_codec::CodecError> for D10Error {
    fn from(error: evidence_codec::CodecError) -> Self {
        Self::Codec(error.to_string())
    }
}

impl From<replay_index::ReplayIndexError> for D10Error {
    fn from(error: replay_index::ReplayIndexError) -> Self {
        Self::Replay(error.to_string())
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn sha256_update_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GrantKind {
    Content(ContentKind),
    Metadata(MetadataGrantKind),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GrantHandle {
    pub(crate) source_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) kind: GrantKind,
    pub(crate) source_fingerprint: [u8; 32],
    pub(crate) epoch: i64,
    pub(crate) nonce: [u8; 16],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AuthenticatedGrant {
    pub(crate) source_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) access_domain: String,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) source_key: i64,
    pub(crate) owner: EvidenceOwner,
}

impl AuthenticatedGrant {
    fn with_session(&self, session_id: Option<String>) -> Result<Self, D10Error> {
        let owner = EvidenceOwner::new(
            self.source_id.clone(),
            session_id.clone(),
            self.access_domain.clone(),
        )
        .map_err(|_| D10Error::InvalidInput("invalid owner session"))?;
        Ok(Self {
            source_id: self.source_id.clone(),
            session_id,
            access_domain: self.access_domain.clone(),
            grant_binding: self.grant_binding,
            source_key: self.source_key,
            owner,
        })
    }
}

fn content_kind_name(kind: ContentKind) -> Result<String, D10Error> {
    let value = serde_json::to_value(kind)?;
    value
        .as_str()
        .map(str::to_owned)
        .ok_or(D10Error::InvalidInput(
            "content kind serialization is not a string",
        ))
}

fn grant_kind_name(kind: GrantKind) -> Result<String, D10Error> {
    match kind {
        GrantKind::Content(kind) => content_kind_name(kind),
        GrantKind::Metadata(kind) => Ok(kind.as_str().to_owned()),
    }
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
    source_fingerprint: [u8; 32],
    epoch: i64,
    nonce: [u8; 16],
    access_domain: &str,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-v2-d10-grant/1\0");
    sha256_update_field(&mut hash, kind_name.as_bytes());
    hash.update(source_fingerprint);
    hash.update(epoch.to_be_bytes());
    hash.update(nonce);
    sha256_update_field(&mut hash, access_domain.as_bytes());
    hash.finalize().into()
}

fn validate_text_field(
    field: &'static str,
    value: &str,
    max_bytes: usize,
    forbid_nul: bool,
) -> Result<(), D10Error> {
    if value.is_empty() || value.len() > max_bytes || (forbid_nul && value.contains('\0')) {
        return Err(D10Error::InvalidInput(field));
    }
    Ok(())
}

fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    max_bytes: usize,
) -> Result<(), D10Error> {
    if let Some(text) = value {
        validate_text_field(field, text, max_bytes, false)?;
    }
    Ok(())
}

fn validate_locator(locator: &ObservationLocator) -> Result<(), D10Error> {
    if locator.source_key <= 0 {
        return Err(D10Error::InvalidInput("source_key is not positive"));
    }
    validate_optional_text(
        "session_id",
        locator.session_id.as_deref(),
        MAX_SESSION_BYTES,
    )?;
    validate_text_field("event_id", &locator.event_id, MAX_EVENT_ID_BYTES, true)?;
    if locator.history_sequence == 0 {
        return Err(D10Error::InvalidInput("history_sequence is not positive"));
    }
    if locator.observed_at_unix_ns > i64::MAX as u64 {
        return Err(D10Error::InvalidInput(
            "observed timestamp exceeds SQLite range",
        ));
    }
    validate_optional_text(
        "operation_id",
        locator.operation_id.as_deref(),
        MAX_IDENTITY_BYTES,
    )?;
    validate_optional_text(
        "worker_id",
        locator.worker_id.as_deref(),
        MAX_IDENTITY_BYTES,
    )?;
    validate_optional_text("turn_id", locator.turn_id.as_deref(), MAX_IDENTITY_BYTES)?;
    Ok(())
}

/// Persist a grant scope through the existing typed `ContentGrantScope`
/// contract. Rotation disables older rows only when the caller revokes them;
/// `authenticate_grant` always requires an exact enabled persisted row.
/// Re-persisting the same revoked access domain never re-enables it; callers
/// must rotate to a fresh epoch/nonce after revocation.
pub(crate) fn persist_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
    session_id: Option<String>,
    epoch: i64,
    nonce: [u8; 16],
) -> Result<GrantHandle, D10Error> {
    if epoch <= 0 {
        return Err(D10Error::InvalidInput("grant epoch is not positive"));
    }
    if let Some(session) = session_id.as_deref() {
        validate_text_field("session_id", session, MAX_SESSION_BYTES, true)?;
    }
    let source_id = scope.source_id().as_str().to_owned();
    validate_text_field("source_id", &source_id, MAX_SOURCE_BYTES, true)?;
    let kind = scope.kind();
    let kind_name = content_kind_name(kind)?;
    let source_fingerprint = scope.source_fingerprint();
    let access_domain = derive_access_domain(source_fingerprint, epoch, nonce);
    let grant_binding =
        derive_grant_binding(&kind_name, source_fingerprint, epoch, nonce, &access_domain);
    let source_key: i64 = connection
        .query_row(
            "SELECT source_key FROM d10_sources WHERE source_id = ?1",
            [&source_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(D10Error::InvalidInput("grant source is not registered"))?;
    let inserted = connection.execute(
        "INSERT INTO d10_grants
         (access_domain, source_key, source_id, kind, source_fingerprint, epoch, nonce,
          grant_binding, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)
         ON CONFLICT(access_domain) DO NOTHING",
        params![
            access_domain,
            source_key,
            source_id,
            kind_name,
            source_fingerprint.as_slice(),
            epoch,
            nonce.as_slice(),
            grant_binding.as_slice(),
        ],
    )?;
    if inserted == 0 {
        let enabled: i64 = connection.query_row(
            "SELECT enabled FROM d10_grants WHERE access_domain = ?1",
            [&access_domain],
            |row| row.get(0),
        )?;
        if enabled != 1 {
            return Err(D10Error::GrantChanged);
        }
    }
    Ok(GrantHandle {
        source_id,
        session_id,
        kind: GrantKind::Content(kind),
        source_fingerprint,
        epoch,
        nonce,
    })
}

/// Persist a metadata-only grant scope through the same D10 grant row and
/// authentication path used by content grants.  This keeps metadata kinds
/// (`usage`, `trace_span`, `metric_point`, `trace_span_summary`) distinct from
/// the content-kind vocabulary while preserving exact fingerprint/epoch/nonce
/// and revocation semantics.
pub(crate) fn persist_metadata_grant(
    connection: &Connection,
    scope: &MetadataGrantScope,
    session_id: Option<String>,
    epoch: i64,
    nonce: [u8; 16],
) -> Result<GrantHandle, D10Error> {
    if epoch <= 0 {
        return Err(D10Error::InvalidInput("grant epoch is not positive"));
    }
    if let Some(session) = session_id.as_deref() {
        validate_text_field("session_id", session, MAX_SESSION_BYTES, true)?;
    }
    let source_id = scope.source_id().as_str().to_owned();
    validate_text_field("source_id", &source_id, MAX_SOURCE_BYTES, true)?;
    let kind = scope.kind();
    let kind_name = kind.as_str().to_owned();
    let source_fingerprint = scope.source_fingerprint();
    let access_domain = derive_access_domain(source_fingerprint, epoch, nonce);
    let grant_binding =
        derive_grant_binding(&kind_name, source_fingerprint, epoch, nonce, &access_domain);
    let source_key: i64 = connection
        .query_row(
            "SELECT source_key FROM d10_sources WHERE source_id = ?1",
            [&source_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(D10Error::InvalidInput("grant source is not registered"))?;
    let inserted = connection.execute(
        "INSERT INTO d10_grants
         (access_domain, source_key, source_id, kind, source_fingerprint, epoch, nonce,
          grant_binding, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)
         ON CONFLICT(access_domain) DO NOTHING",
        params![
            access_domain,
            source_key,
            source_id,
            kind_name,
            source_fingerprint.as_slice(),
            epoch,
            nonce.as_slice(),
            grant_binding.as_slice(),
        ],
    )?;
    if inserted == 0 {
        let enabled: i64 = connection.query_row(
            "SELECT enabled FROM d10_grants WHERE access_domain = ?1",
            [&access_domain],
            |row| row.get(0),
        )?;
        if enabled != 1 {
            return Err(D10Error::GrantChanged);
        }
    }
    Ok(GrantHandle {
        source_id,
        session_id,
        kind: GrantKind::Metadata(kind),
        source_fingerprint,
        epoch,
        nonce,
    })
}

pub(crate) fn revoke_grant(connection: &Connection, access_domain: &str) -> Result<(), D10Error> {
    let changed = connection.execute(
        "UPDATE d10_grants SET enabled = 0 WHERE access_domain = ?1",
        [access_domain],
    )?;
    if changed != 1 {
        return Err(D10Error::GrantChanged);
    }
    Ok(())
}

/// Authenticate a caller-supplied grant handle against the persisted grant row
/// before any block metadata or compressed frame is decoded.
pub(crate) fn authenticate_grant(
    connection: &Connection,
    handle: &GrantHandle,
) -> Result<AuthenticatedGrant, D10Error> {
    if handle.epoch <= 0 {
        return Err(D10Error::InvalidInput("grant epoch is not positive"));
    }
    let kind_name = grant_kind_name(handle.kind)?;
    let access_domain = derive_access_domain(handle.source_fingerprint, handle.epoch, handle.nonce);
    let expected_binding = derive_grant_binding(
        &kind_name,
        handle.source_fingerprint,
        handle.epoch,
        handle.nonce,
        &access_domain,
    );
    type StoredGrantHandleRow = (i64, Vec<u8>, i64, Vec<u8>, Vec<u8>, i64);
    let stored: Option<StoredGrantHandleRow> = connection
        .query_row(
            "SELECT source_key, source_fingerprint, epoch, nonce, grant_binding, enabled
             FROM d10_grants
             WHERE access_domain = ?1 AND source_id = ?2 AND kind = ?3",
            params![access_domain, handle.source_id, kind_name],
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
    let Some((source_key, fingerprint, epoch, nonce, binding, enabled)) = stored else {
        return Err(D10Error::GrantChanged);
    };
    if enabled != 1
        || fingerprint.as_slice() != handle.source_fingerprint
        || epoch != handle.epoch
        || nonce.as_slice() != handle.nonce
        || binding.as_slice() != expected_binding
    {
        return Err(D10Error::GrantChanged);
    }
    let owner = EvidenceOwner::new(
        handle.source_id.clone(),
        handle.session_id.clone(),
        access_domain.clone(),
    )
    .map_err(|_| D10Error::InvalidInput("invalid grant owner"))?;
    Ok(AuthenticatedGrant {
        source_id: handle.source_id.clone(),
        session_id: handle.session_id.clone(),
        access_domain,
        grant_binding: expected_binding,
        source_key,
        owner,
    })
}

fn authenticate_persisted_block(
    connection: &Connection,
    block_source_id: &str,
    session_id: Option<&str>,
    access_domain: &str,
    expected_binding: [u8; 32],
) -> Result<AuthenticatedGrant, D10Error> {
    authenticate_persisted_block_with_enabled(
        connection,
        block_source_id,
        session_id,
        access_domain,
        expected_binding,
        true,
    )
}

fn authenticate_persisted_block_with_enabled(
    connection: &Connection,
    block_source_id: &str,
    session_id: Option<&str>,
    access_domain: &str,
    expected_binding: [u8; 32],
    require_enabled: bool,
) -> Result<AuthenticatedGrant, D10Error> {
    type StoredPersistedGrantRow = (i64, String, String, Vec<u8>, i64, Vec<u8>, Vec<u8>, i64);
    let stored: Option<StoredPersistedGrantRow> = connection
        .query_row(
            "SELECT source_key, source_id, kind, source_fingerprint, epoch, nonce,
                    grant_binding, enabled
             FROM d10_grants WHERE access_domain = ?1",
            [access_domain],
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
    let Some((source_key, source_id, kind, fingerprint, epoch, nonce, binding, enabled)) = stored
    else {
        return Err(D10Error::GrantChanged);
    };
    if (require_enabled && enabled != 1) || source_id != block_source_id {
        return Err(D10Error::GrantChanged);
    }
    let fingerprint: [u8; 32] = fingerprint
        .try_into()
        .map_err(|_| D10Error::Corrupt("persisted grant fingerprint length"))?;
    let nonce: [u8; 16] = nonce
        .try_into()
        .map_err(|_| D10Error::Corrupt("persisted grant nonce length"))?;
    let binding_bytes: [u8; 32] = binding
        .try_into()
        .map_err(|_| D10Error::Corrupt("persisted grant binding length"))?;
    let derived_domain = derive_access_domain(fingerprint, epoch, nonce);
    if derived_domain != access_domain {
        return Err(D10Error::GrantChanged);
    }
    let derived_binding = derive_grant_binding(&kind, fingerprint, epoch, nonce, &derived_domain);
    if derived_binding != binding_bytes || derived_binding != expected_binding {
        return Err(D10Error::ScopeDenied);
    }
    let owner = EvidenceOwner::new(
        block_source_id.to_owned(),
        session_id.map(str::to_owned),
        access_domain.to_owned(),
    )
    .map_err(|_| D10Error::ScopeDenied)?;
    Ok(AuthenticatedGrant {
        source_id: block_source_id.to_owned(),
        session_id: session_id.map(str::to_owned),
        access_domain: access_domain.to_owned(),
        grant_binding: derived_binding,
        source_key,
        owner,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FixtureRecord {
    source_index: usize,
    source_id: String,
    source_key: i64,
    history_sequence: u64,
    payload: Vec<u8>,
    event_digest: [u8; 32],
    observation: StoredObservation,
}

impl FixtureRecord {
    fn session_id(&self) -> Option<&str> {
        self.observation.identity.session_id.as_deref()
    }
}

fn fixture_salt() -> u64 {
    let digest = Sha256::digest(SEED.to_string().as_bytes());
    u64::from_be_bytes(digest[..8].try_into().expect("SHA-256 prefix length"))
}

fn session_name(index: usize) -> String {
    format!("session-{index:04}")
}

fn make_fixture_record(
    source_index: usize,
    source_key: i64,
    history_sequence: u64,
    number: usize,
    session_override: Option<&str>,
) -> Result<FixtureRecord, D10Error> {
    let source_id = SOURCES
        .get(source_index)
        .copied()
        .ok_or(D10Error::InvalidInput("unknown fixture source index"))?
        .to_owned();
    let turn = number / 2;
    let value = (fixture_salt() + number as u64) % 4_093;
    let result = if number.is_multiple_of(2) {
        "started"
    } else if value.is_multiple_of(11) {
        "failed"
    } else {
        "succeeded"
    };
    let session_id = session_override
        .map(str::to_owned)
        .unwrap_or_else(|| session_name(turn % TOOL_SESSIONS_PER_SOURCE));
    let observation = StoredObservation {
        event_id: format!("fixture-event-{number:09}"),
        revision: 0,
        identity: crate::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id),
            worker_id: turn
                .is_multiple_of(4)
                .then(|| format!("synthetic-worker-{}", turn % 3)),
            turn_id: Some(format!("turn-{turn:09}")),
            operation_id: Some(format!("operation-{turn:09}")),
        },
        observed_at_unix_ns: BASE_TIME_NS + u64::from(SEED) + (turn / 4) as u64,
        kind: ObservationKind::Tool {
            category: "other".to_owned(),
            result: result.to_owned(),
            operation: None,
        },
    };
    let payload = serde_json::to_vec(&observation)?;
    let event_digest = sha256(&payload);
    Ok(FixtureRecord {
        source_index,
        source_id,
        source_key,
        history_sequence,
        payload,
        event_digest,
        observation,
    })
}

fn fixture_records() -> Result<Vec<FixtureRecord>, D10Error> {
    let mut records = Vec::with_capacity(TOOL_RECORDS_PER_SOURCE * SOURCES.len());
    for (source_index, _) in SOURCES.iter().enumerate() {
        let source_key = (source_index + 1) as i64;
        let first_batch_sequence = source_index * 40 + 1;
        for number in 0..TOOL_RECORDS_PER_SOURCE {
            let batch_offset = number / ADMISSION_BATCH_RECORDS;
            let history_sequence = (first_batch_sequence + batch_offset) as u64;
            records.push(make_fixture_record(
                source_index,
                source_key,
                history_sequence,
                number,
                None,
            )?);
        }
    }
    Ok(records)
}

fn canonical_a01_digest(records: &[FixtureRecord]) -> Result<String, D10Error> {
    let mut ordered = records.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        left.source_index
            .cmp(&right.source_index)
            .then_with(|| {
                left.observation
                    .event_id
                    .as_bytes()
                    .cmp(right.observation.event_id.as_bytes())
            })
            .then_with(|| left.observation.revision.cmp(&right.observation.revision))
    });
    let mut digest = Sha256::new();
    for record in ordered {
        let kind = serde_json::to_value(&record.observation.kind)?;
        let fact = json!([
            record.observation.event_id,
            record.observation.revision,
            record.observation.observed_at_unix_ns,
            "session",
            record.observation.identity.session_id,
            record.observation.identity.worker_id,
            record.observation.identity.turn_id,
            record.observation.identity.operation_id,
            kind,
            null,
        ]);
        let encoded = serde_json::to_vec(&fact)?;
        let owner = serde_json::to_vec(&record.source_id)?;
        digest.update(b"[");
        digest.update(owner);
        digest.update(b",");
        digest.update(&encoded[1..]);
        digest.update(b"\n");
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn record_envelope(record: &FixtureRecord) -> EvidenceEnvelopeV4 {
    EvidenceEnvelopeV4 {
        history_sequence: record.history_sequence,
        observed_at_unix_ns: record.observation.observed_at_unix_ns,
        event_id: record.observation.event_id.clone(),
        revision: record.observation.revision,
        event_digest: record.event_digest,
        worker_id: record.observation.identity.worker_id.clone(),
        turn_id: record.observation.identity.turn_id.clone(),
        operation_id: record.observation.identity.operation_id.clone(),
        payload: record.payload.clone(),
    }
}

fn record_archived_locator(
    record: &FixtureRecord,
    block_id: i64,
    record_ordinal: u8,
    record_digest: [u8; 32],
) -> ObservationLocator {
    ObservationLocator {
        source_key: record.source_key,
        session_id: record.observation.identity.session_id.clone(),
        event_id: record.observation.event_id.clone(),
        revision: record.observation.revision,
        history_sequence: record.history_sequence,
        event_digest: record.event_digest,
        operation_id: record.observation.identity.operation_id.clone(),
        observed_at_unix_ns: record.observation.observed_at_unix_ns,
        worker_id: record.observation.identity.worker_id.clone(),
        turn_id: record.observation.identity.turn_id.clone(),
        state: LocatorState::Archive {
            block_id,
            record_ordinal,
            record_digest,
        },
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct CompactEntry {
    pub(crate) locator: ObservationLocator,
    pub(crate) envelope_bytes: Vec<u8>,
}

impl fmt::Debug for CompactEntry {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompactEntry")
            .field("locator", &self.locator)
            .field("envelope_bytes_len", &self.envelope_bytes.len())
            .field("envelope_bytes", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug)]
struct PlannedBlock {
    block_id: i64,
    source_key: i64,
    owner: EvidenceOwner,
    grant_binding: [u8; 32],
    first_observed_at_unix_ns: u64,
    last_observed_at_unix_ns: u64,
    entries: Vec<CompactEntry>,
}

fn build_fixture_plan(
    records: &[FixtureRecord],
    source_grants: &BTreeMap<String, AuthenticatedGrant>,
) -> Result<Vec<PlannedBlock>, D10Error> {
    let mut groups: BTreeMap<(i64, Option<String>), Vec<usize>> = BTreeMap::new();
    for (index, record) in records.iter().enumerate() {
        groups
            .entry((record.source_key, record.session_id().map(str::to_owned)))
            .or_default()
            .push(index);
    }
    let mut blocks = Vec::new();
    let mut next_block_id = 1i64;
    for ((source_key, session_id), mut indexes) in groups {
        let first_record = indexes
            .first()
            .map(|index| &records[*index])
            .ok_or(D10Error::InvalidInput("empty fixture group"))?;
        let base_auth = source_grants
            .get(&first_record.source_id)
            .ok_or(D10Error::InvalidInput("missing fixture source grant"))?;
        let owner = EvidenceOwner::new(
            first_record.source_id.clone(),
            session_id.clone(),
            base_auth.access_domain.clone(),
        )
        .map_err(|_| D10Error::InvalidInput("invalid fixture owner"))?;
        indexes.sort_by(|left, right| {
            let left = &records[*left].observation;
            let right = &records[*right].observation;
            left.observed_at_unix_ns
                .cmp(&right.observed_at_unix_ns)
                .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
                .then_with(|| left.revision.cmp(&right.revision))
        });
        for chunk in indexes.chunks(COMPACT_MAX_RECORDS) {
            if chunk.is_empty() {
                continue;
            }
            let block_id = next_block_id;
            next_block_id += 1;
            let mut entries = Vec::with_capacity(chunk.len());
            let mut first_observed = u64::MAX;
            let mut last_observed = 0u64;
            for (ordinal, index) in chunk.iter().enumerate() {
                let record = &records[*index];
                let envelope = record_envelope(record)
                    .encode()
                    .map_err(|_| D10Error::Envelope("fixture envelope failed validation"))?;
                let record_digest = sha256(&envelope);
                first_observed = first_observed.min(record.observation.observed_at_unix_ns);
                last_observed = last_observed.max(record.observation.observed_at_unix_ns);
                entries.push(CompactEntry {
                    locator: record_archived_locator(
                        record,
                        block_id,
                        ordinal as u8,
                        record_digest,
                    ),
                    envelope_bytes: envelope,
                });
            }
            blocks.push(PlannedBlock {
                block_id,
                source_key,
                owner: owner.clone(),
                grant_binding: base_auth.grant_binding,
                first_observed_at_unix_ns: first_observed,
                last_observed_at_unix_ns: last_observed,
                entries,
            });
        }
    }
    Ok(blocks)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct MetaLayout {
    header_prefix: usize,
    dictionaries: usize,
    times: usize,
    entries: usize,
    inline_replay: usize,
}

#[derive(Clone)]
struct HeaderRead<'a> {
    frame_version: u8,
    codec_id: u8,
    flags: u8,
    metadata_version: u16,
    record_count: usize,
    uncompressed_len: usize,
    compressed_len: usize,
    payload_sha256: [u8; 32],
    header_digest: [u8; 32],
    source_key: i64,
    block_id: i64,
    source_id: String,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    header_len: usize,
    compressed: &'a [u8],
}

impl fmt::Debug for HeaderRead<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeaderRead")
            .field("frame_version", &self.frame_version)
            .field("codec_id", &self.codec_id)
            .field("flags", &self.flags)
            .field("metadata_version", &self.metadata_version)
            .field("record_count", &self.record_count)
            .field("uncompressed_len", &self.uncompressed_len)
            .field("compressed_len", &self.compressed_len)
            .field("payload_sha256", &self.payload_sha256)
            .field("header_digest", &self.header_digest)
            .field("source_key", &self.source_key)
            .field("block_id", &self.block_id)
            .field("source_id", &self.source_id)
            .field("session_id", &self.session_id)
            .field("access_domain", &self.access_domain)
            .field("grant_binding", &self.grant_binding)
            .field("header_len", &self.header_len)
            .field("compressed_len_bytes", &self.compressed.len())
            .field("compressed", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedCompactBlock {
    pub(crate) block_id: i64,
    pub(crate) source_key: i64,
    pub(crate) owner: EvidenceOwner,
    pub(crate) grant_binding: [u8; 32],
    pub(crate) flags: u8,
    pub(crate) metadata_version: u16,
    pub(crate) record_count: usize,
    pub(crate) uncompressed_len: usize,
    pub(crate) compressed_len: usize,
    pub(crate) header_len: usize,
    pub(crate) payload_sha256: [u8; 32],
    pub(crate) header_digest: [u8; 32],
    pub(crate) first_observed_at_unix_ns: u64,
    pub(crate) last_observed_at_unix_ns: u64,
    metadata_len: usize,
    records_len: usize,
    layout: MetaLayout,
    inline_replay: Option<BTreeMap<(Vec<u8>, u32), usize>>,
    pub(crate) entries: Vec<CompactEntry>,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct EncodedCompactBlock {
    frame: Vec<u8>,
    block_id: i64,
    source_key: i64,
    owner: EvidenceOwner,
    grant_binding: [u8; 32],
    flags: u8,
    metadata_version: u16,
    record_count: usize,
    uncompressed_len: usize,
    compressed_len: usize,
    header_len: usize,
    payload_sha256: [u8; 32],
    header_digest: [u8; 32],
    first_observed_at_unix_ns: u64,
    last_observed_at_unix_ns: u64,
    metadata_len: usize,
    records_len: usize,
    layout: MetaLayout,
    entries: Vec<CompactEntry>,
}

impl fmt::Debug for EncodedCompactBlock {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedCompactBlock")
            .field("frame_len", &self.frame.len())
            .field("frame", &"[REDACTED]")
            .field("block_id", &self.block_id)
            .field("source_key", &self.source_key)
            .field("owner", &self.owner)
            .field("grant_binding", &self.grant_binding)
            .field("flags", &self.flags)
            .field("metadata_version", &self.metadata_version)
            .field("record_count", &self.record_count)
            .field("uncompressed_len", &self.uncompressed_len)
            .field("compressed_len", &self.compressed_len)
            .field("header_len", &self.header_len)
            .field("payload_sha256", &self.payload_sha256)
            .field("header_digest", &self.header_digest)
            .field("first_observed_at_unix_ns", &self.first_observed_at_unix_ns)
            .field("last_observed_at_unix_ns", &self.last_observed_at_unix_ns)
            .field("metadata_len", &self.metadata_len)
            .field("records_len", &self.records_len)
            .field("layout", &self.layout)
            .field("entries", &self.entries)
            .finish()
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8], D10Error> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(D10Error::Corrupt("length overflow"))?;
        if end > self.bytes.len() {
            return Err(D10Error::Truncated);
        }
        let bytes = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(bytes)
    }

    fn read_u8(&mut self) -> Result<u8, D10Error> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, D10Error> {
        let bytes = self.read_exact(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, D10Error> {
        let bytes = self.read_exact(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, D10Error> {
        let bytes = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, D10Error> {
        let bytes = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_string(&mut self, max_bytes: usize, field: &'static str) -> Result<String, D10Error> {
        let len = self.read_u16()? as usize;
        if len == 0 || len > max_bytes {
            return Err(D10Error::Corrupt(field));
        }
        let bytes = self.read_exact(len)?;
        let text = std::str::from_utf8(bytes).map_err(|_| D10Error::Corrupt(field))?;
        Ok(text.to_owned())
    }

    fn read_optional_string(
        &mut self,
        max_bytes: usize,
        field: &'static str,
    ) -> Result<Option<String>, D10Error> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string(max_bytes, field)?)),
            _ => Err(D10Error::Corrupt(field)),
        }
    }

    fn read_varint(&mut self) -> Result<u64, D10Error> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if shift >= 64 || (low << shift) >> shift != low {
                return Err(D10Error::Corrupt("varint overflow"));
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(D10Error::Corrupt("varint is too long"))
    }
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn write_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn write_optional_string(out: &mut Vec<u8>, value: Option<&str>) {
    match value {
        Some(text) => {
            out.push(1);
            write_string(out, text);
        }
        None => out.push(0),
    }
}

fn write_string_dictionary(out: &mut Vec<u8>, values: &[String]) {
    out.extend_from_slice(&(values.len() as u16).to_le_bytes());
    for value in values {
        write_string(out, value);
    }
}

fn read_string_dictionary(
    reader: &mut Reader<'_>,
    max_bytes: usize,
    field: &'static str,
) -> Result<Vec<String>, D10Error> {
    let count = reader.read_u16()? as usize;
    if count > COMPACT_MAX_RECORDS {
        return Err(D10Error::Corrupt(field));
    }
    let mut values = Vec::with_capacity(count);
    for _ in 0..count {
        values.push(reader.read_string(max_bytes, field)?);
    }
    Ok(values)
}

fn collect_dictionary<'a>(
    values: impl Iterator<Item = Option<&'a str>>,
    max_bytes: usize,
    field: &'static str,
) -> Result<Vec<String>, D10Error> {
    let mut set = BTreeSet::new();
    for text in values.flatten() {
        validate_text_field(field, text, max_bytes, false)?;
        set.insert(text.to_owned());
    }
    if set.len() > 254 {
        return Err(D10Error::TooManyRecords {
            count: set.len(),
            limit: 254,
        });
    }
    Ok(set.into_iter().collect())
}

fn dictionary_ref(
    dictionary: &[String],
    value: Option<&str>,
    field: &'static str,
) -> Result<u8, D10Error> {
    match value {
        None => Ok(0),
        Some(text) => dictionary
            .iter()
            .position(|item| item == text)
            .map(|index| (index + 1) as u8)
            .ok_or(D10Error::Corrupt(field)),
    }
}

fn dictionary_value(
    dictionary: &[String],
    reference: u8,
    field: &'static str,
) -> Result<Option<String>, D10Error> {
    if reference == 0 {
        return Ok(None);
    }
    dictionary
        .get(usize::from(reference - 1))
        .cloned()
        .map(Some)
        .ok_or(D10Error::Corrupt(field))
}

fn build_time_dictionary(entries: &[CompactEntry]) -> Result<(Vec<u64>, Vec<u8>), D10Error> {
    let mut unique = BTreeSet::new();
    for entry in entries {
        if entry.locator.observed_at_unix_ns > i64::MAX as u64 {
            return Err(D10Error::InvalidInput(
                "observed timestamp exceeds SQLite range",
            ));
        }
        unique.insert(entry.locator.observed_at_unix_ns);
    }
    let times = unique.into_iter().collect::<Vec<_>>();
    if times.is_empty() || times.len() > COMPACT_MAX_RECORDS {
        return Err(D10Error::Corrupt("time dictionary bound"));
    }
    let mut encoded = Vec::new();
    encoded.extend_from_slice(&(times.len() as u16).to_le_bytes());
    encoded.extend_from_slice(&times[0].to_le_bytes());
    let mut previous = times[0];
    for time in times.iter().skip(1) {
        if *time <= previous {
            return Err(D10Error::Corrupt(
                "time dictionary is not strictly increasing",
            ));
        }
        write_varint(&mut encoded, *time - previous);
        previous = *time;
    }
    Ok((times, encoded))
}

fn parse_time_dictionary(reader: &mut Reader<'_>) -> Result<Vec<u64>, D10Error> {
    let count = reader.read_u16()? as usize;
    if count == 0 || count > COMPACT_MAX_RECORDS {
        return Err(D10Error::Corrupt("time dictionary count"));
    }
    let base = reader.read_u64()?;
    if base > i64::MAX as u64 {
        return Err(D10Error::Corrupt(
            "time dictionary base exceeds SQLite range",
        ));
    }
    let mut times = Vec::with_capacity(count);
    times.push(base);
    let mut previous = base;
    for _ in 1..count {
        let delta = reader.read_varint()?;
        if delta == 0 {
            return Err(D10Error::Corrupt("time dictionary delta is zero"));
        }
        let next = previous
            .checked_add(delta)
            .ok_or(D10Error::Corrupt("time dictionary overflow"))?;
        if next > i64::MAX as u64 {
            return Err(D10Error::Corrupt("time dictionary exceeds SQLite range"));
        }
        times.push(next);
        previous = next;
    }
    Ok(times)
}

fn state_code(state: &LocatorState) -> u8 {
    match state {
        LocatorState::Hot => 0,
        LocatorState::Archive { .. } => 1,
        LocatorState::Retired => 2,
    }
}

fn zstd_compress_bounded(payload: &[u8]) -> Result<Vec<u8>, D10Error> {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), COMPACT_ZSTD_LEVEL)
        .map_err(|_| D10Error::CompressionFailed)?;
    encoder
        .window_log(COMPACT_ZSTD_WINDOW_LOG_MAX)
        .map_err(|_| D10Error::CompressionFailed)?;
    encoder
        .include_checksum(false)
        .map_err(|_| D10Error::CompressionFailed)?;
    encoder
        .set_pledged_src_size(Some(payload.len() as u64))
        .map_err(|_| D10Error::CompressionFailed)?;
    encoder
        .write_all(payload)
        .map_err(|_| D10Error::CompressionFailed)?;
    let compressed = encoder.finish().map_err(|_| D10Error::CompressionFailed)?;
    if compressed.is_empty() || compressed.len() > COMPACT_MAX_COMPRESSED_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: compressed.len(),
            limit: COMPACT_MAX_COMPRESSED_BYTES,
        });
    }
    Ok(compressed)
}

fn validate_zstd_header(compressed: &[u8]) -> Result<(), D10Error> {
    if compressed.len() < 5 {
        return Err(D10Error::Corrupt("Zstd header is truncated"));
    }
    let magic = &compressed[..4];
    if LEGACY_ZSTD_MAGICS.iter().any(|legacy| magic == legacy) {
        return Err(D10Error::Corrupt("legacy Zstd frame is unsupported"));
    }
    if magic != ZSTD_MAGIC {
        return Err(D10Error::Corrupt("invalid Zstd magic"));
    }
    let descriptor = compressed[4];
    if descriptor & 0x08 != 0 {
        return Err(D10Error::Corrupt("reserved Zstd descriptor bit is set"));
    }
    let dictionary_flag = descriptor & 0x03;
    let single_segment = descriptor & 0x20 != 0;
    let content_size_flag = descriptor >> 6;
    let mut offset = 5usize;
    if !single_segment {
        let window_descriptor = *compressed
            .get(offset)
            .ok_or(D10Error::Corrupt("Zstd window descriptor missing"))?;
        offset += 1;
        let exponent = u32::from(window_descriptor >> 3) + 10;
        let base = 1u64
            .checked_shl(exponent)
            .ok_or(D10Error::Corrupt("Zstd window exponent overflow"))?;
        let window_size = base + (base >> 3) * u64::from(window_descriptor & 7);
        if window_size > COMPACT_MAX_ZSTD_WINDOW_BYTES as u64 {
            return Err(D10Error::Corrupt("Zstd window exceeds 256 KiB"));
        }
    }
    let dictionary_bytes = match dictionary_flag {
        0 => 0usize,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    offset = offset
        .checked_add(dictionary_bytes)
        .ok_or(D10Error::Corrupt("Zstd header overflow"))?;
    if offset > compressed.len() {
        return Err(D10Error::Corrupt("Zstd header is truncated"));
    }
    let content_size_bytes = match content_size_flag {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let header_end = offset
        .checked_add(content_size_bytes)
        .ok_or(D10Error::Corrupt("Zstd header overflow"))?;
    if header_end > compressed.len() {
        return Err(D10Error::Corrupt("Zstd header is truncated"));
    }
    if single_segment {
        let size = match content_size_bytes {
            1 => u64::from(compressed[offset]),
            2 => {
                u64::from(u16::from_le_bytes([
                    compressed[offset],
                    compressed[offset + 1],
                ])) + 256
            }
            4 => u64::from(u32::from_le_bytes([
                compressed[offset],
                compressed[offset + 1],
                compressed[offset + 2],
                compressed[offset + 3],
            ])),
            8 => u64::from_le_bytes(
                compressed[offset..offset + 8]
                    .try_into()
                    .map_err(|_| D10Error::Corrupt("Zstd content size"))?,
            ),
            _ => return Err(D10Error::Corrupt("Zstd content size")),
        };
        if size > COMPACT_MAX_ZSTD_WINDOW_BYTES as u64 {
            return Err(D10Error::Corrupt("Zstd content size exceeds 256 KiB"));
        }
    }
    Ok(())
}

fn zstd_decompress_bounded(compressed: &[u8], declared_len: usize) -> Result<Vec<u8>, D10Error> {
    validate_zstd_header(compressed)?;
    let mut decoder = zstd::stream::read::Decoder::with_buffer(compressed)
        .map_err(|_| D10Error::Corrupt("Zstd decoder initialization"))?
        .single_frame();
    decoder
        .window_log_max(COMPACT_ZSTD_WINDOW_LOG_MAX)
        .map_err(|_| D10Error::Corrupt("Zstd window limit"))?;
    let mut output = Vec::with_capacity(declared_len);
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                if output.len().saturating_add(read) > declared_len {
                    return Err(D10Error::Corrupt("Zstd expansion exceeds declared length"));
                }
                output.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(D10Error::Corrupt("Zstd payload is corrupt")),
        }
    }
    decoder
        .finish_frame()
        .map_err(|_| D10Error::Corrupt("Zstd frame did not finish"))?;
    let remaining: &[u8] = decoder.into_inner();
    if !remaining.is_empty() {
        return Err(D10Error::TrailingData);
    }
    if output.len() != declared_len {
        return Err(D10Error::ChecksumMismatch);
    }
    Ok(output)
}

fn validate_envelope_entry(
    auth: &AuthenticatedGrant,
    block_id: i64,
    ordinal: usize,
    entry: &CompactEntry,
) -> Result<(), D10Error> {
    validate_locator(&entry.locator)?;
    if entry.locator.source_key != auth.source_key {
        return Err(D10Error::ScopeDenied);
    }
    if entry.locator.session_id != auth.owner.session_id().map(str::to_owned) {
        return Err(D10Error::ScopeDenied);
    }
    let LocatorState::Archive {
        block_id: slot_block,
        record_ordinal,
        record_digest,
    } = entry.locator.state
    else {
        return Err(D10Error::InvalidInput(
            "compact block accepts only archived locators",
        ));
    };
    if slot_block != block_id || usize::from(record_ordinal) != ordinal || ordinal > 127 {
        return Err(D10Error::InvalidSlot);
    }
    let envelope_digest = sha256(&entry.envelope_bytes);
    if envelope_digest != record_digest {
        return Err(D10Error::Corrupt(
            "record digest does not match exact envelope bytes",
        ));
    }
    let envelope = EvidenceEnvelopeV4::decode(&entry.envelope_bytes)
        .map_err(|_| D10Error::Envelope("exact envelope bytes do not decode"))?;
    if envelope.history_sequence != entry.locator.history_sequence
        || envelope.observed_at_unix_ns != entry.locator.observed_at_unix_ns
        || envelope.event_id != entry.locator.event_id
        || envelope.revision != entry.locator.revision
        || envelope.event_digest != entry.locator.event_digest
        || envelope.worker_id != entry.locator.worker_id
        || envelope.turn_id != entry.locator.turn_id
        || envelope.operation_id != entry.locator.operation_id
    {
        return Err(D10Error::Corrupt(
            "envelope fields do not match locator metadata",
        ));
    }
    if sha256(&envelope.payload) != entry.locator.event_digest {
        return Err(D10Error::Corrupt(
            "event digest does not match exact external event bytes",
        ));
    }
    Ok(())
}

type BuiltMetadataAndRecords = (Vec<u8>, Vec<u8>, u64, u64, MetaLayout);

fn build_metadata_and_records(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    frame_flag: u8,
) -> Result<BuiltMetadataAndRecords, D10Error> {
    if entries.is_empty() {
        return Err(D10Error::TooManyRecords {
            count: 0,
            limit: COMPACT_MAX_RECORDS,
        });
    }
    if entries.len() > COMPACT_MAX_RECORDS {
        return Err(D10Error::TooManyRecords {
            count: entries.len(),
            limit: COMPACT_MAX_RECORDS,
        });
    }
    for (ordinal, entry) in entries.iter().enumerate() {
        validate_envelope_entry(auth, block_id, ordinal, entry)?;
    }
    let mut key_set = BTreeSet::new();
    let mut digest_set = BTreeSet::new();
    let mut first = u64::MAX;
    let mut last = 0u64;
    for entry in entries {
        let key = (
            entry.locator.event_id.as_bytes().to_vec(),
            entry.locator.revision,
        );
        if !key_set.insert(key) {
            return Err(D10Error::DuplicateInBatch);
        }
        let digest_key = (entry.locator.event_digest, entry.locator.revision);
        if !digest_set.insert(digest_key) {
            return Err(D10Error::ExternalBytesConflict);
        }
        first = first.min(entry.locator.observed_at_unix_ns);
        last = last.max(entry.locator.observed_at_unix_ns);
    }
    if first > last {
        return Err(D10Error::Corrupt("empty observation range"));
    }
    let session_dict = collect_dictionary(
        entries
            .iter()
            .map(|entry| entry.locator.session_id.as_deref()),
        MAX_SESSION_BYTES,
        "session dictionary",
    )?;
    let operation_dict = collect_dictionary(
        entries
            .iter()
            .map(|entry| entry.locator.operation_id.as_deref()),
        MAX_IDENTITY_BYTES,
        "operation dictionary",
    )?;
    let worker_dict = collect_dictionary(
        entries
            .iter()
            .map(|entry| entry.locator.worker_id.as_deref()),
        MAX_IDENTITY_BYTES,
        "worker dictionary",
    )?;
    let turn_dict = collect_dictionary(
        entries.iter().map(|entry| entry.locator.turn_id.as_deref()),
        MAX_IDENTITY_BYTES,
        "turn dictionary",
    )?;
    let (times, time_dictionary) = build_time_dictionary(entries)?;

    let inline_replay = frame_flag == FLAG_INLINE_REPLAY;
    let external_locator_map = frame_flag == FLAG_EXTERNAL_INLINE_REPLAY;
    if !matches!(
        frame_flag,
        0 | FLAG_INLINE_REPLAY | FLAG_EXTERNAL_INLINE_REPLAY
    ) {
        return Err(D10Error::InvalidInput("compact frame flag is unsupported"));
    }
    let flags = frame_flag;
    let mut metadata = Vec::new();
    metadata.extend_from_slice(&COMPACT_META_MAGIC);
    metadata.extend_from_slice(&COMPACT_META_VERSION.to_le_bytes());
    metadata.extend_from_slice(&u16::from(flags).to_le_bytes());
    metadata.extend_from_slice(&auth.source_key.to_le_bytes());
    metadata.extend_from_slice(&block_id.to_le_bytes());
    write_string(&mut metadata, auth.owner.source_id());
    write_optional_string(&mut metadata, auth.owner.session_id());
    write_string(&mut metadata, auth.owner.access_domain());
    metadata.extend_from_slice(&auth.grant_binding);
    metadata.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    metadata.extend_from_slice(&first.to_le_bytes());
    metadata.extend_from_slice(&last.to_le_bytes());
    let header_prefix_len = metadata.len();
    let dict_start = metadata.len();
    write_string_dictionary(&mut metadata, &session_dict);
    write_string_dictionary(&mut metadata, &operation_dict);
    write_string_dictionary(&mut metadata, &worker_dict);
    write_string_dictionary(&mut metadata, &turn_dict);
    let dict_end = metadata.len();
    metadata.extend_from_slice(&time_dictionary);
    let times_end = metadata.len();
    for entry in entries {
        let locator = &entry.locator;
        write_string(&mut metadata, &locator.event_id);
        metadata.extend_from_slice(&locator.revision.to_le_bytes());
        write_varint(&mut metadata, locator.history_sequence);
        metadata.push(dictionary_ref(
            &session_dict,
            locator.session_id.as_deref(),
            "session ref",
        )?);
        metadata.push(dictionary_ref(
            &operation_dict,
            locator.operation_id.as_deref(),
            "operation ref",
        )?);
        metadata.push(dictionary_ref(
            &worker_dict,
            locator.worker_id.as_deref(),
            "worker ref",
        )?);
        metadata.push(dictionary_ref(
            &turn_dict,
            locator.turn_id.as_deref(),
            "turn ref",
        )?);
        let time_ref = times
            .iter()
            .position(|time| *time == locator.observed_at_unix_ns)
            .ok_or(D10Error::Corrupt("time reference"))?;
        metadata.push((time_ref + 1) as u8);
        metadata.push(state_code(&locator.state));
        if !external_locator_map {
            metadata.extend_from_slice(&locator.event_digest);
            match locator.state {
                LocatorState::Archive { record_digest, .. } => {
                    metadata.push(1);
                    metadata.extend_from_slice(&record_digest);
                }
                _ => {
                    return Err(D10Error::InvalidInput(
                        "block metadata state is not archived",
                    ));
                }
            }
        }
    }
    let entries_end = metadata.len();
    if inline_replay {
        let mut order = (0..entries.len()).collect::<Vec<_>>();
        order.sort_by(|left, right| {
            entries[*left]
                .locator
                .event_id
                .as_bytes()
                .cmp(entries[*right].locator.event_id.as_bytes())
                .then_with(|| {
                    entries[*left]
                        .locator
                        .revision
                        .cmp(&entries[*right].locator.revision)
                })
        });
        metadata.extend_from_slice(&(order.len() as u16).to_le_bytes());
        for index in order {
            let entry = &entries[index];
            metadata.push(index as u8);
            write_string(&mut metadata, &entry.locator.event_id);
            metadata.extend_from_slice(&entry.locator.revision.to_le_bytes());
            metadata.extend_from_slice(&entry.locator.event_digest);
            match entry.locator.state {
                LocatorState::Archive { record_digest, .. } => {
                    metadata.extend_from_slice(&record_digest);
                }
                _ => {
                    return Err(D10Error::InvalidInput(
                        "inline replay requires archive state",
                    ));
                }
            }
        }
    }
    let replay_end = metadata.len();
    let mut records = Vec::new();
    for entry in entries {
        let len =
            u32::try_from(entry.envelope_bytes.len()).map_err(|_| D10Error::BlockTooLarge {
                bytes: usize::MAX,
                limit: COMPACT_MAX_UNCOMPRESSED_BYTES,
            })?;
        records.extend_from_slice(&len.to_le_bytes());
        records.extend_from_slice(&entry.envelope_bytes);
    }
    let combined = metadata
        .len()
        .checked_add(records.len())
        .ok_or(D10Error::BlockTooLarge {
            bytes: usize::MAX,
            limit: COMPACT_MAX_UNCOMPRESSED_BYTES,
        })?;
    if combined > COMPACT_MAX_UNCOMPRESSED_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: combined,
            limit: COMPACT_MAX_UNCOMPRESSED_BYTES,
        });
    }
    let layout = MetaLayout {
        header_prefix: header_prefix_len,
        dictionaries: dict_end - dict_start,
        times: times_end - dict_end,
        entries: entries_end - times_end,
        inline_replay: replay_end - entries_end,
    };
    metadata.extend_from_slice(&records);
    Ok((metadata, records, first, last, layout))
}

fn encode_compact_block(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    inline_replay: bool,
) -> Result<EncodedCompactBlock, D10Error> {
    encode_compact_block_with_flag(
        auth,
        block_id,
        entries,
        if inline_replay { FLAG_INLINE_REPLAY } else { 0 },
    )
}

fn encode_compact_block_for_arm(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    arm: Arm,
) -> Result<EncodedCompactBlock, D10Error> {
    if !arm.is_compact() {
        return Err(D10Error::InvalidInput(
            "compact encoder requires a compact arm",
        ));
    }
    encode_compact_block_with_flag(auth, block_id, entries, arm.compact_flag())
}

fn encode_compact_block_with_flag(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    frame_flag: u8,
) -> Result<EncodedCompactBlock, D10Error> {
    if block_id <= 0 {
        return Err(D10Error::InvalidInput("block_id is not positive"));
    }
    let (uncompressed, records, first, last, layout) =
        build_metadata_and_records(auth, block_id, entries, frame_flag)?;
    let records_len = records.len();
    let metadata_len = uncompressed.len() - records_len;
    let payload_sha256 = sha256(&uncompressed);
    let compressed = zstd_compress_bounded(&uncompressed)?;
    let uncompressed_len = uncompressed.len();
    let compressed_len = compressed.len();
    let flags = frame_flag;
    let mut variable = Vec::new();
    variable.extend_from_slice(&auth.source_key.to_le_bytes());
    variable.extend_from_slice(&block_id.to_le_bytes());
    write_string(&mut variable, auth.owner.source_id());
    write_optional_string(&mut variable, auth.owner.session_id());
    write_string(&mut variable, auth.owner.access_domain());
    variable.extend_from_slice(&auth.grant_binding);
    let header_len = COMPACT_FIXED_HEADER_BYTES + variable.len();
    if header_len > COMPACT_MAX_HEADER_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: header_len,
            limit: COMPACT_MAX_HEADER_BYTES,
        });
    }
    let mut frame = Vec::with_capacity(header_len + compressed_len);
    frame.extend_from_slice(&COMPACT_MAGIC);
    frame.push(COMPACT_VERSION);
    frame.push(COMPACT_CODEC);
    frame.push(flags);
    frame.push(0);
    frame.extend_from_slice(&COMPACT_META_VERSION.to_le_bytes());
    frame.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    frame.extend_from_slice(&(uncompressed_len as u32).to_le_bytes());
    frame.extend_from_slice(&(compressed_len as u32).to_le_bytes());
    frame.extend_from_slice(&payload_sha256);
    frame.extend_from_slice(&[0u8; 32]);
    debug_assert_eq!(frame.len(), COMPACT_FIXED_HEADER_BYTES);
    let mut hasher = Sha256::new();
    hasher.update(b"agenturm-v2-d10-block-header/1\0");
    hasher.update(&frame[..56]);
    hasher.update(&variable);
    let header_digest: [u8; 32] = hasher.finalize().into();
    frame[56..88].copy_from_slice(&header_digest);
    frame.extend_from_slice(&variable);
    frame.extend_from_slice(&compressed);
    Ok(EncodedCompactBlock {
        frame,
        block_id,
        source_key: auth.source_key,
        owner: auth.owner.clone(),
        grant_binding: auth.grant_binding,
        flags,
        metadata_version: COMPACT_META_VERSION,
        record_count: entries.len(),
        uncompressed_len,
        compressed_len,
        header_len,
        payload_sha256,
        header_digest,
        first_observed_at_unix_ns: first,
        last_observed_at_unix_ns: last,
        metadata_len,
        records_len,
        layout,
        entries: entries.to_vec(),
    })
}

fn parse_fixed_and_variable_header<'a>(
    auth: &AuthenticatedGrant,
    expected_block_id: i64,
    frame: &'a [u8],
) -> Result<HeaderRead<'a>, D10Error> {
    if frame.len() < COMPACT_FIXED_HEADER_BYTES {
        return Err(D10Error::Truncated);
    }
    if frame.len() > COMPACT_MAX_FRAME_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: frame.len(),
            limit: COMPACT_MAX_FRAME_BYTES,
        });
    }
    if frame[..8] != COMPACT_MAGIC {
        return Err(D10Error::Corrupt("compact magic"));
    }
    let frame_version = frame[8];
    if frame_version != COMPACT_VERSION {
        return Err(D10Error::Corrupt("unsupported compact frame version"));
    }
    let codec_id = frame[9];
    if codec_id != COMPACT_CODEC {
        return Err(D10Error::Corrupt("unsupported compact codec"));
    }
    let flags = frame[10];
    if !matches!(flags, 0 | FLAG_INLINE_REPLAY | FLAG_EXTERNAL_INLINE_REPLAY) {
        return Err(D10Error::Corrupt("unsupported compact flags"));
    }
    if frame[11] != 0 {
        return Err(D10Error::Corrupt("nonzero reserved header byte"));
    }
    let metadata_version = u16::from_le_bytes([frame[12], frame[13]]);
    if metadata_version != COMPACT_META_VERSION {
        return Err(D10Error::Corrupt("unsupported metadata version"));
    }
    let record_count = u16::from_le_bytes([frame[14], frame[15]]) as usize;
    if record_count == 0 || record_count > COMPACT_MAX_RECORDS {
        return Err(D10Error::Corrupt("record count exceeds the 128-record cap"));
    }
    let uncompressed_len =
        u32::from_le_bytes([frame[16], frame[17], frame[18], frame[19]]) as usize;
    if uncompressed_len == 0 || uncompressed_len > COMPACT_MAX_UNCOMPRESSED_BYTES {
        return Err(D10Error::Corrupt(
            "uncompressed length exceeds the 256 KiB cap",
        ));
    }
    let compressed_len = u32::from_le_bytes([frame[20], frame[21], frame[22], frame[23]]) as usize;
    if compressed_len == 0 || compressed_len > COMPACT_MAX_COMPRESSED_BYTES {
        return Err(D10Error::Corrupt("compressed length exceeds the codec cap"));
    }
    let payload_sha256: [u8; 32] = frame[24..56].try_into().map_err(|_| D10Error::Truncated)?;
    let header_digest: [u8; 32] = frame[56..88].try_into().map_err(|_| D10Error::Truncated)?;
    let mut reader = Reader::new(&frame[COMPACT_FIXED_HEADER_BYTES..]);
    let source_key = reader.read_i64()?;
    let block_id = reader.read_i64()?;
    let source_id = reader.read_string(MAX_SOURCE_BYTES, "header source")?;
    let session_id = reader.read_optional_string(MAX_SESSION_BYTES, "header session")?;
    let access_domain = reader.read_string(MAX_ACCESS_DOMAIN_BYTES, "header access domain")?;
    let binding = reader.read_exact(32)?;
    let grant_binding: [u8; 32] = binding.try_into().map_err(|_| D10Error::Truncated)?;
    let variable_len = reader.offset;
    let header_len = COMPACT_FIXED_HEADER_BYTES + variable_len;
    if header_len > COMPACT_MAX_HEADER_BYTES {
        return Err(D10Error::Corrupt("header exceeds bound"));
    }
    let expected_len = header_len
        .checked_add(compressed_len)
        .ok_or(D10Error::Truncated)?;
    if frame.len() < expected_len {
        return Err(D10Error::Truncated);
    }
    if frame.len() > expected_len {
        return Err(D10Error::TrailingData);
    }
    if source_key != auth.source_key
        || block_id != expected_block_id
        || source_id != auth.owner.source_id()
        || session_id != auth.owner.session_id().map(str::to_owned)
        || access_domain != auth.owner.access_domain()
        || grant_binding != auth.grant_binding
    {
        return Err(D10Error::ScopeDenied);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"agenturm-v2-d10-block-header/1\0");
    hasher.update(&frame[..56]);
    hasher.update(&frame[COMPACT_FIXED_HEADER_BYTES..header_len]);
    let expected_digest: [u8; 32] = hasher.finalize().into();
    if expected_digest != header_digest {
        return Err(D10Error::Corrupt("block header digest mismatch"));
    }
    let compressed = &frame[header_len..expected_len];
    Ok(HeaderRead {
        frame_version,
        codec_id,
        flags,
        metadata_version,
        record_count,
        uncompressed_len,
        compressed_len,
        payload_sha256,
        header_digest,
        source_key,
        block_id,
        source_id,
        session_id,
        access_domain,
        grant_binding,
        header_len,
        compressed,
    })
}

fn decode_compact_frame(
    auth: &AuthenticatedGrant,
    expected_block_id: i64,
    frame: &[u8],
) -> Result<DecodedCompactBlock, D10Error> {
    decode_compact_payload(parse_fixed_and_variable_header(
        auth,
        expected_block_id,
        frame,
    )?)
}

fn decode_compact_payload(header: HeaderRead<'_>) -> Result<DecodedCompactBlock, D10Error> {
    let payload = zstd_decompress_bounded(header.compressed, header.uncompressed_len)?;
    if sha256(&payload) != header.payload_sha256 {
        return Err(D10Error::ChecksumMismatch);
    }
    let mut reader = Reader::new(&payload);
    let magic = reader.read_exact(8)?;
    if magic != COMPACT_META_MAGIC {
        return Err(D10Error::Corrupt("metadata magic"));
    }
    let meta_version = reader.read_u16()?;
    if meta_version != COMPACT_META_VERSION {
        return Err(D10Error::Corrupt("metadata version"));
    }
    let meta_flags = reader.read_u16()?;
    if meta_flags != u16::from(header.flags) {
        return Err(D10Error::Corrupt("metadata flags"));
    }
    let meta_source_key = reader.read_i64()?;
    let meta_block_id = reader.read_i64()?;
    let meta_source_id = reader.read_string(MAX_SOURCE_BYTES, "metadata source")?;
    let meta_session_id = reader.read_optional_string(MAX_SESSION_BYTES, "metadata session")?;
    let meta_access_domain =
        reader.read_string(MAX_ACCESS_DOMAIN_BYTES, "metadata access domain")?;
    let binding_bytes = reader.read_exact(32)?;
    let meta_binding: [u8; 32] = binding_bytes.try_into().map_err(|_| D10Error::Truncated)?;
    let meta_count = reader.read_u16()? as usize;
    let first_observed_at_unix_ns = reader.read_u64()?;
    let last_observed_at_unix_ns = reader.read_u64()?;
    if meta_source_key != header.source_key
        || meta_block_id != header.block_id
        || meta_source_id != header.source_id
        || meta_session_id != header.session_id
        || meta_access_domain != header.access_domain
        || meta_binding != header.grant_binding
        || meta_count != header.record_count
    {
        return Err(D10Error::Corrupt(
            "metadata identity differs from authenticated header",
        ));
    }
    let header_prefix = reader.offset;
    let session_dict = read_string_dictionary(&mut reader, MAX_SESSION_BYTES, "session dict")?;
    let operation_dict = read_string_dictionary(&mut reader, MAX_IDENTITY_BYTES, "operation dict")?;
    let worker_dict = read_string_dictionary(&mut reader, MAX_IDENTITY_BYTES, "worker dict")?;
    let turn_dict = read_string_dictionary(&mut reader, MAX_IDENTITY_BYTES, "turn dict")?;
    let dictionaries_len = reader.offset - header_prefix;
    let times_start = reader.offset;
    let times = parse_time_dictionary(&mut reader)?;
    let times_len = reader.offset - times_start;
    let entries_start = reader.offset;
    let mut locators = Vec::with_capacity(header.record_count);
    let mut key_set = BTreeSet::new();
    let mut digest_set = BTreeSet::new();
    for ordinal in 0..header.record_count {
        let event_id = reader.read_string(MAX_EVENT_ID_BYTES, "record event id")?;
        let revision = reader.read_u32()?;
        let history_sequence = reader.read_varint()?;
        if history_sequence == 0 {
            return Err(D10Error::Corrupt("record history sequence is zero"));
        }
        let session_ref = reader.read_u8()?;
        let operation_ref = reader.read_u8()?;
        let worker_ref = reader.read_u8()?;
        let turn_ref = reader.read_u8()?;
        let time_ref = reader.read_u8()?;
        let state = reader.read_u8()?;
        let (event_digest, record_digest) = if header.flags == FLAG_EXTERNAL_INLINE_REPLAY {
            ([0; 32], [0; 32])
        } else {
            let event_digest: [u8; 32] = reader
                .read_exact(32)?
                .try_into()
                .map_err(|_| D10Error::Truncated)?;
            let digest_present = reader.read_u8()?;
            if digest_present != 1 {
                return Err(D10Error::Corrupt(
                    "archive record is missing its record digest",
                ));
            }
            let record_digest: [u8; 32] = reader
                .read_exact(32)?
                .try_into()
                .map_err(|_| D10Error::Truncated)?;
            (event_digest, record_digest)
        };
        if state != 1 {
            return Err(D10Error::Corrupt("block record state is not archive"));
        }
        let session_id = dictionary_value(&session_dict, session_ref, "session ref")?;
        let operation_id = dictionary_value(&operation_dict, operation_ref, "operation ref")?;
        let worker_id = dictionary_value(&worker_dict, worker_ref, "worker ref")?;
        let turn_id = dictionary_value(&turn_dict, turn_ref, "turn ref")?;
        if time_ref == 0 || usize::from(time_ref) > times.len() {
            return Err(D10Error::Corrupt("time ref"));
        }
        let observed_at_unix_ns = times[usize::from(time_ref - 1)];
        if session_id != meta_session_id {
            return Err(D10Error::Corrupt(
                "locator session differs from block owner",
            ));
        }
        if !key_set.insert((event_id.as_bytes().to_vec(), revision)) {
            return Err(D10Error::Corrupt("duplicate exact key within block"));
        }
        if header.flags != FLAG_EXTERNAL_INLINE_REPLAY
            && !digest_set.insert((event_digest, revision))
        {
            return Err(D10Error::ExternalBytesConflict);
        }
        locators.push(ObservationLocator {
            source_key: header.source_key,
            session_id,
            event_id,
            revision,
            history_sequence,
            event_digest,
            operation_id,
            observed_at_unix_ns,
            worker_id,
            turn_id,
            state: LocatorState::Archive {
                block_id: header.block_id,
                record_ordinal: ordinal as u8,
                record_digest,
            },
        });
    }
    let entries_len = reader.offset - entries_start;
    let replay_start = reader.offset;
    let mut inline_replay = None;
    if header.flags & FLAG_INLINE_REPLAY != 0 {
        let replay_count = reader.read_u16()? as usize;
        if replay_count != header.record_count {
            return Err(D10Error::Corrupt("inline replay count"));
        }
        let mut seen = vec![false; header.record_count];
        let mut previous_key: Option<(Vec<u8>, u32)> = None;
        let mut replay_map = BTreeMap::new();
        for _ in 0..replay_count {
            let ordinal = usize::from(reader.read_u8()?);
            if ordinal >= header.record_count || seen[ordinal] {
                return Err(D10Error::Corrupt("inline replay ordinal"));
            }
            let event_id = reader.read_string(MAX_EVENT_ID_BYTES, "replay event id")?;
            let revision = reader.read_u32()?;
            let event_digest: [u8; 32] = reader
                .read_exact(32)?
                .try_into()
                .map_err(|_| D10Error::Truncated)?;
            let record_digest: [u8; 32] = reader
                .read_exact(32)?
                .try_into()
                .map_err(|_| D10Error::Truncated)?;
            let locator = locators
                .get(ordinal)
                .ok_or(D10Error::Corrupt("inline replay locator"))?;
            let LocatorState::Archive {
                record_digest: stored_record_digest,
                ..
            } = locator.state
            else {
                return Err(D10Error::Corrupt("inline replay state"));
            };
            if locator.event_id != event_id
                || locator.revision != revision
                || locator.event_digest != event_digest
                || stored_record_digest != record_digest
            {
                return Err(D10Error::Corrupt(
                    "inline replay entry differs from metadata",
                ));
            }
            let key = (event_id.as_bytes().to_vec(), revision);
            if let Some(previous) = &previous_key
                && previous >= &key
            {
                return Err(D10Error::Corrupt(
                    "inline replay keys are not strictly sorted",
                ));
            }
            replay_map.insert(key.clone(), ordinal);
            previous_key = Some(key);
            seen[ordinal] = true;
        }
        if seen.iter().any(|seen| !seen) {
            return Err(D10Error::Corrupt("inline replay is incomplete"));
        }
        inline_replay = Some(replay_map);
    }
    let replay_len = reader.offset - replay_start;
    let metadata_len = reader.offset;
    let mut entries = Vec::with_capacity(header.record_count);
    for (ordinal, mut locator) in locators.into_iter().enumerate() {
        let len = reader.read_u32()? as usize;
        let envelope_bytes = reader.read_exact(len)?.to_vec();
        let record_digest = if header.flags == FLAG_EXTERNAL_INLINE_REPLAY {
            let envelope = EvidenceEnvelopeV4::decode(&envelope_bytes)
                .map_err(|_| D10Error::Envelope("archived envelope does not decode"))?;
            let event_digest = sha256(&envelope.payload);
            let record_digest = sha256(&envelope_bytes);
            locator.event_digest = event_digest;
            locator.state = LocatorState::Archive {
                block_id: header.block_id,
                record_ordinal: u8::try_from(ordinal)
                    .map_err(|_| D10Error::Corrupt("external locator ordinal range"))?,
                record_digest,
            };
            if !digest_set.insert((event_digest, locator.revision)) {
                return Err(D10Error::ExternalBytesConflict);
            }
            record_digest
        } else {
            let LocatorState::Archive { record_digest, .. } = locator.state else {
                return Err(D10Error::Corrupt("decoded locator state"));
            };
            record_digest
        };
        if sha256(&envelope_bytes) != record_digest {
            return Err(D10Error::Corrupt(
                "record digest does not match envelope bytes",
            ));
        }
        let envelope = EvidenceEnvelopeV4::decode(&envelope_bytes)
            .map_err(|_| D10Error::Envelope("archived envelope does not decode"))?;
        if envelope.history_sequence != locator.history_sequence
            || envelope.observed_at_unix_ns != locator.observed_at_unix_ns
            || envelope.event_id != locator.event_id
            || envelope.revision != locator.revision
            || envelope.event_digest != locator.event_digest
            || envelope.worker_id != locator.worker_id
            || envelope.turn_id != locator.turn_id
            || envelope.operation_id != locator.operation_id
        {
            return Err(D10Error::Corrupt(
                "envelope fields differ from decoded locator",
            ));
        }
        if sha256(&envelope.payload) != locator.event_digest {
            return Err(D10Error::Corrupt(
                "envelope external event bytes digest mismatch",
            ));
        }
        let observed = locator.observed_at_unix_ns;
        if observed < first_observed_at_unix_ns || observed > last_observed_at_unix_ns {
            return Err(D10Error::Corrupt("observed time outside block range"));
        }
        entries.push(CompactEntry {
            locator,
            envelope_bytes,
        });
        let _ = ordinal;
    }
    if reader.remaining() != 0 {
        return Err(D10Error::TrailingData);
    }
    let records_len = payload.len() - metadata_len;
    let owner = EvidenceOwner::new(
        header.source_id.clone(),
        header.session_id.clone(),
        header.access_domain.clone(),
    )
    .map_err(|_| D10Error::Corrupt("decoded owner"))?;
    Ok(DecodedCompactBlock {
        block_id: header.block_id,
        source_key: header.source_key,
        owner,
        grant_binding: header.grant_binding,
        flags: header.flags,
        metadata_version: header.metadata_version,
        record_count: header.record_count,
        uncompressed_len: header.uncompressed_len,
        compressed_len: header.compressed_len,
        header_len: header.header_len,
        payload_sha256: header.payload_sha256,
        header_digest: header.header_digest,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
        metadata_len,
        records_len,
        layout: MetaLayout {
            header_prefix,
            dictionaries: dictionaries_len,
            times: times_len,
            entries: entries_len,
            inline_replay: replay_len,
        },
        inline_replay,
        entries,
    })
}

struct CompactRowHeader {
    block_id: i64,
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    metadata_version: i64,
    frame_version: i64,
    codec_id: i64,
    flags: i64,
    record_count: i64,
    uncompressed_len: i64,
    compressed_len: i64,
    header_len: i64,
    first_observed_at_unix_ns: i64,
    last_observed_at_unix_ns: i64,
    payload_sha256: Vec<u8>,
    header_digest: Vec<u8>,
    frame_len: i64,
}

fn read_compact_block_by_id_auth(
    connection: &Connection,
    auth: &AuthenticatedGrant,
    block_id: i64,
) -> Result<DecodedCompactBlock, D10Error> {
    read_compact_block_with_budget(connection, auth, block_id, None)
}

#[cfg(test)]
pub(crate) fn read_compact_block_with_decode_budget(
    connection: &Connection,
    grant: &GrantHandle,
    block_id: i64,
    remaining_bytes: usize,
    remaining_records: usize,
) -> Result<DecodedCompactBlock, D10Error> {
    let auth = authenticate_grant(connection, grant)?;
    read_compact_block_with_budget(
        connection,
        &auth,
        block_id,
        Some((remaining_bytes, remaining_records)),
    )
}

fn read_compact_block_with_budget(
    connection: &Connection,
    auth: &AuthenticatedGrant,
    block_id: i64,
    remaining: Option<(usize, usize)>,
) -> Result<DecodedCompactBlock, D10Error> {
    if block_id <= 0 {
        return Err(D10Error::BlockNotFound);
    }
    let header = connection
        .query_row(
            "SELECT block_id, source_key, source_id, session_id, access_domain, grant_binding,
                    metadata_version, frame_version, codec_id, flags, record_count,
                    uncompressed_len, compressed_len, header_len,
                    first_observed_at_unix_ns, last_observed_at_unix_ns,
                    payload_sha256, header_digest, length(frame)
             FROM d10_compact_blocks WHERE block_id = ?1",
            [block_id],
            |row| {
                Ok(CompactRowHeader {
                    block_id: row.get(0)?,
                    source_key: row.get(1)?,
                    source_id: row.get(2)?,
                    session_id: row.get(3)?,
                    access_domain: row.get(4)?,
                    grant_binding: row
                        .get::<_, Vec<u8>>(5)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    metadata_version: row.get(6)?,
                    frame_version: row.get(7)?,
                    codec_id: row.get(8)?,
                    flags: row.get(9)?,
                    record_count: row.get(10)?,
                    uncompressed_len: row.get(11)?,
                    compressed_len: row.get(12)?,
                    header_len: row.get(13)?,
                    first_observed_at_unix_ns: row.get(14)?,
                    last_observed_at_unix_ns: row.get(15)?,
                    payload_sha256: row.get(16)?,
                    header_digest: row.get(17)?,
                    frame_len: row.get(18)?,
                })
            },
        )
        .optional()?
        .ok_or(D10Error::BlockNotFound)?;
    if header.source_key != auth.source_key
        || header.source_id != auth.owner.source_id()
        || header.session_id != auth.owner.session_id().map(str::to_owned)
        || header.access_domain != auth.owner.access_domain()
        || header.grant_binding != auth.grant_binding
    {
        return Err(D10Error::ScopeDenied);
    }
    if header.block_id != block_id
        || header.metadata_version != i64::from(COMPACT_META_VERSION)
        || header.frame_version != i64::from(COMPACT_VERSION)
        || header.codec_id != i64::from(COMPACT_CODEC)
        || !(0..=i64::from(FLAG_EXTERNAL_INLINE_REPLAY)).contains(&header.flags)
        || !(1..=COMPACT_MAX_RECORDS as i64).contains(&header.record_count)
        || !(1..=COMPACT_MAX_UNCOMPRESSED_BYTES as i64).contains(&header.uncompressed_len)
        || !(1..=COMPACT_MAX_COMPRESSED_BYTES as i64).contains(&header.compressed_len)
        || !(COMPACT_FIXED_HEADER_BYTES as i64..=COMPACT_MAX_HEADER_BYTES as i64)
            .contains(&header.header_len)
        || header.first_observed_at_unix_ns < 0
        || header.last_observed_at_unix_ns < header.first_observed_at_unix_ns
    {
        return Err(D10Error::Corrupt("stored compact header bounds"));
    }
    let expected_frame_len = header
        .header_len
        .checked_add(header.compressed_len)
        .ok_or(D10Error::Corrupt("stored frame length overflow"))?;
    if header.frame_len != expected_frame_len {
        return Err(D10Error::Corrupt(
            "stored frame length does not match header",
        ));
    }
    if remaining.is_some_and(|(bytes, records)| {
        header.uncompressed_len as usize > bytes || header.record_count as usize > records
    }) {
        return Err(D10Error::DecodeBudgetExceeded);
    }
    let frame: Vec<u8> = connection.query_row(
        "SELECT frame FROM d10_compact_blocks WHERE block_id = ?1",
        [block_id],
        |row| row.get(0),
    )?;
    if frame.len() as i64 != header.frame_len {
        return Err(D10Error::Corrupt("frame length changed"));
    }
    let frame_header = parse_fixed_and_variable_header(auth, block_id, &frame)?;
    // The SQL header is only a preflight hint. A forged smaller hint cannot
    // authorize a larger decode: verify the authenticated frame first.
    if frame_header.uncompressed_len != header.uncompressed_len as usize
        || frame_header.record_count != header.record_count as usize
    {
        return Err(D10Error::Corrupt(
            "SQLite decode bounds differ from verified frame",
        ));
    }
    let decoded = decode_compact_payload(frame_header)?;
    if decoded.source_key != header.source_key
        || decoded.owner.source_id() != header.source_id
        || decoded.owner.session_id() != header.session_id.as_deref()
        || decoded.owner.access_domain() != header.access_domain
        || decoded.grant_binding != header.grant_binding
        || decoded.metadata_version != header.metadata_version as u16
        || decoded.flags != header.flags as u8
        || decoded.record_count != header.record_count as usize
        || decoded.uncompressed_len != header.uncompressed_len as usize
        || decoded.compressed_len != header.compressed_len as usize
        || decoded.header_len != header.header_len as usize
        || decoded.first_observed_at_unix_ns as i64 != header.first_observed_at_unix_ns
        || decoded.last_observed_at_unix_ns as i64 != header.last_observed_at_unix_ns
        || decoded.payload_sha256 != header.payload_sha256.as_slice()
        || decoded.header_digest != header.header_digest.as_slice()
    {
        return Err(D10Error::Corrupt(
            "SQLite header differs from verified compact frame",
        ));
    }
    Ok(decoded)
}

fn read_compact_block_persisted(
    connection: &Connection,
    block_id: i64,
) -> Result<DecodedCompactBlock, D10Error> {
    read_compact_block_persisted_with_enabled(connection, block_id, true)
}

/// Verify a persisted compact block against its stored grant binding even
/// after that grant has been revoked.  Revoked grants still cannot read or
/// replay blocks through authenticated paths; this path exists only for
/// whole-store integrity checks.
pub(crate) fn verify_compact_block_persisted(
    connection: &Connection,
    block_id: i64,
) -> Result<DecodedCompactBlock, D10Error> {
    read_compact_block_persisted_with_enabled(connection, block_id, false)
}

fn read_compact_block_persisted_with_enabled(
    connection: &Connection,
    block_id: i64,
    require_enabled: bool,
) -> Result<DecodedCompactBlock, D10Error> {
    let (source_id, session_id, access_domain, binding): (String, Option<String>, String, Vec<u8>) =
        connection
            .query_row(
                "SELECT source_id, session_id, access_domain, grant_binding
                 FROM d10_compact_blocks WHERE block_id = ?1",
                [block_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
            .ok_or(D10Error::BlockNotFound)?;
    let binding: [u8; 32] = binding
        .try_into()
        .map_err(|_| D10Error::Corrupt("block grant binding length"))?;
    let auth = authenticate_persisted_block_with_enabled(
        connection,
        &source_id,
        session_id.as_deref(),
        &access_domain,
        binding,
        require_enabled,
    )?;
    read_compact_block_by_id_auth(connection, &auth, block_id)
}

fn original_header_digest(
    owner: &EvidenceOwner,
    grant_binding: [u8; 32],
    first_observed_at_unix_ns: u64,
    last_observed_at_unix_ns: u64,
    frame: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"agenturm-v2-d10-original-header/1\0");
    sha256_update_field(&mut hasher, owner.source_id().as_bytes());
    match owner.session_id() {
        Some(session) => {
            hasher.update([1]);
            sha256_update_field(&mut hasher, session.as_bytes());
        }
        None => hasher.update([0]),
    }
    sha256_update_field(&mut hasher, owner.access_domain().as_bytes());
    hasher.update(grant_binding);
    hasher.update(first_observed_at_unix_ns.to_le_bytes());
    hasher.update(last_observed_at_unix_ns.to_le_bytes());
    sha256_update_field(&mut hasher, frame);
    hasher.finalize().into()
}

struct OriginalRowHeader {
    block_id: i64,
    source_key: i64,
    source_id: String,
    session_id: Option<String>,
    access_domain: String,
    grant_binding: [u8; 32],
    frame_version: i64,
    codec_id: i64,
    checksum: Vec<u8>,
    header_digest: Vec<u8>,
    record_count: i64,
    uncompressed_len: i64,
    compressed_len: i64,
    first_observed_at_unix_ns: i64,
    last_observed_at_unix_ns: i64,
    frame_len: i64,
}

fn read_original_block_by_id_auth(
    connection: &Connection,
    auth: &AuthenticatedGrant,
    block_id: i64,
) -> Result<evidence_codec::DecodedBlock, D10Error> {
    let header = connection
        .query_row(
            "SELECT block_id, source_key, source_id, session_id, access_domain, grant_binding,
                    frame_version, codec_id, checksum, header_digest, record_count,
                    uncompressed_len, compressed_len, first_observed_at_unix_ns,
                    last_observed_at_unix_ns, length(frame)
             FROM d10_orig_blocks WHERE block_id = ?1",
            [block_id],
            |row| {
                Ok(OriginalRowHeader {
                    block_id: row.get(0)?,
                    source_key: row.get(1)?,
                    source_id: row.get(2)?,
                    session_id: row.get(3)?,
                    access_domain: row.get(4)?,
                    grant_binding: row
                        .get::<_, Vec<u8>>(5)?
                        .try_into()
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    frame_version: row.get(6)?,
                    codec_id: row.get(7)?,
                    checksum: row.get(8)?,
                    header_digest: row.get(9)?,
                    record_count: row.get(10)?,
                    uncompressed_len: row.get(11)?,
                    compressed_len: row.get(12)?,
                    first_observed_at_unix_ns: row.get(13)?,
                    last_observed_at_unix_ns: row.get(14)?,
                    frame_len: row.get(15)?,
                })
            },
        )
        .optional()?
        .ok_or(D10Error::BlockNotFound)?;
    if header.source_key != auth.source_key
        || header.source_id != auth.owner.source_id()
        || header.session_id != auth.owner.session_id().map(str::to_owned)
        || header.access_domain != auth.owner.access_domain()
        || header.grant_binding != auth.grant_binding
    {
        return Err(D10Error::ScopeDenied);
    }
    if header.block_id != block_id
        || header.frame_version != 1
        || header.codec_id != 1
        || header.record_count < 1
        || header.record_count > COMPACT_MAX_RECORDS as i64
        || header.uncompressed_len < 1
        || header.uncompressed_len > COMPACT_MAX_UNCOMPRESSED_BYTES as i64
        || header.compressed_len < 1
        || header.compressed_len > COMPACT_MAX_COMPRESSED_BYTES as i64
        || header.frame_len != header.compressed_len + evidence_codec::HEADER_BYTES as i64
    {
        return Err(D10Error::Corrupt("stored original block header bounds"));
    }
    let frame: Vec<u8> = connection.query_row(
        "SELECT frame FROM d10_orig_blocks WHERE block_id = ?1",
        [block_id],
        |row| row.get(0),
    )?;
    if frame.len() as i64 != header.frame_len {
        return Err(D10Error::Corrupt("original frame length changed"));
    }
    let decoded = evidence_codec::decode_block(&frame)?;
    if decoded.record_count != header.record_count as usize
        || decoded.uncompressed_len != header.uncompressed_len as usize
        || decoded.compressed_len != header.compressed_len as usize
        || decoded.checksum != header.checksum.as_slice()
    {
        return Err(D10Error::Corrupt(
            "original SQLite header differs from D01 frame",
        ));
    }
    let expected_header_digest = original_header_digest(
        &auth.owner,
        auth.grant_binding,
        header.first_observed_at_unix_ns as u64,
        header.last_observed_at_unix_ns as u64,
        &frame,
    );
    if expected_header_digest != header.header_digest.as_slice() {
        return Err(D10Error::Corrupt("original header digest mismatch"));
    }
    Ok(decoded)
}

fn make_authenticated(
    owner: &EvidenceOwner,
    source_key: i64,
    binding: [u8; 32],
) -> AuthenticatedGrant {
    AuthenticatedGrant {
        source_id: owner.source_id().to_owned(),
        session_id: owner.session_id().map(str::to_owned),
        access_domain: owner.access_domain().to_owned(),
        grant_binding: binding,
        source_key,
        owner: owner.clone(),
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

const ORIGINAL_SCHEMA: &str = r#"
CREATE TABLE d10_orig_blocks (
    block_id INTEGER NOT NULL PRIMARY KEY CHECK(typeof(block_id) = 'integer' AND block_id > 0),
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    source_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    session_id TEXT
        CHECK(session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    access_domain TEXT NOT NULL COLLATE BINARY REFERENCES d10_grants(access_domain)
        CHECK(length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    grant_binding BLOB NOT NULL
        CHECK(typeof(grant_binding) = 'blob' AND length(grant_binding) = 32),
    frame_version INTEGER NOT NULL CHECK(frame_version = 1),
    codec_id INTEGER NOT NULL CHECK(codec_id = 1),
    checksum BLOB NOT NULL CHECK(typeof(checksum) = 'blob' AND length(checksum) = 32),
    header_digest BLOB NOT NULL
        CHECK(typeof(header_digest) = 'blob' AND length(header_digest) = 32),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 128),
    uncompressed_len INTEGER NOT NULL CHECK(uncompressed_len BETWEEN 1 AND 262144),
    compressed_len INTEGER NOT NULL CHECK(compressed_len BETWEEN 1 AND 524288),
    first_observed_at_unix_ns INTEGER NOT NULL CHECK(first_observed_at_unix_ns >= 0),
    last_observed_at_unix_ns INTEGER NOT NULL
        CHECK(last_observed_at_unix_ns >= first_observed_at_unix_ns),
    archived_at_unix_ns INTEGER NOT NULL CHECK(archived_at_unix_ns >= 0),
    frame BLOB NOT NULL
        CHECK(typeof(frame) = 'blob' AND length(frame) BETWEEN 57 AND 524344),
    CHECK(length(frame) = 56 + compressed_len)
);

CREATE INDEX d10_orig_blocks_by_owner
    ON d10_orig_blocks(source_key, session_id, access_domain, block_id);

CREATE TABLE d10_orig_locators (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    session_id TEXT
        CHECK(session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    history_sequence INTEGER NOT NULL CHECK(typeof(history_sequence) = 'integer' AND history_sequence > 0),
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    operation_id TEXT
        CHECK(operation_id IS NULL OR length(CAST(operation_id AS BLOB)) BETWEEN 1 AND 512),
    observed_at_unix_ns INTEGER NOT NULL
        CHECK(typeof(observed_at_unix_ns) = 'integer' AND observed_at_unix_ns >= 0),
    worker_id TEXT
        CHECK(worker_id IS NULL OR length(CAST(worker_id AS BLOB)) BETWEEN 1 AND 512),
    turn_id TEXT
        CHECK(turn_id IS NULL OR length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 512),
    state TEXT NOT NULL COLLATE BINARY CHECK(state IN ('hot', 'archive', 'retired')),
    block_id INTEGER REFERENCES d10_orig_blocks(block_id),
    record_ordinal INTEGER CHECK(record_ordinal IS NULL OR record_ordinal BETWEEN 0 AND 127),
    record_digest BLOB
        CHECK(record_digest IS NULL OR (typeof(record_digest) = 'blob' AND length(record_digest) = 32)),
    PRIMARY KEY(source_key, event_id, revision),
    UNIQUE(block_id, record_ordinal),
    UNIQUE(source_key, event_digest, revision),
    FOREIGN KEY(source_key, history_sequence) REFERENCES d10_batches(source_key, sequence),
    CHECK(
        (state = 'archive' AND block_id IS NOT NULL AND record_ordinal IS NOT NULL
         AND record_digest IS NOT NULL AND typeof(record_digest) = 'blob'
         AND length(record_digest) = 32)
        OR
        (state IN ('hot', 'retired') AND block_id IS NULL AND record_ordinal IS NULL
         AND record_digest IS NULL)
    )
) WITHOUT ROWID;

CREATE INDEX d10_orig_locators_by_sequence
    ON d10_orig_locators(source_key, history_sequence, event_id, revision);

CREATE INDEX d10_orig_locators_owner_time
    ON d10_orig_locators(source_key, session_id, observed_at_unix_ns DESC, event_id COLLATE BINARY, revision);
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

const EXTERNAL_LOCATOR_SCHEMA: &str = r#"
CREATE TABLE d14_locator_maps (
    block_id INTEGER NOT NULL PRIMARY KEY
        REFERENCES d10_compact_blocks(block_id) CHECK(block_id > 0),
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    record_count INTEGER NOT NULL CHECK(record_count BETWEEN 1 AND 128),
    map_version INTEGER NOT NULL CHECK(map_version = 1),
    map_uncompressed_len INTEGER NOT NULL
        CHECK(map_uncompressed_len BETWEEN 1 AND 49152),
    map_digest BLOB NOT NULL
        CHECK(typeof(map_digest) = 'blob' AND length(map_digest) = 32),
    locator_frame BLOB NOT NULL
        CHECK(typeof(locator_frame) = 'blob' AND length(locator_frame) BETWEEN 1 AND 49152)
) WITHOUT ROWID;
"#;

const LOOKUP_SCHEMA: &str = r#"
CREATE TABLE d10_lookup_replay (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    event_digest BLOB NOT NULL
        CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    record_digest BLOB
        CHECK(record_digest IS NULL OR
              (typeof(record_digest) = 'blob' AND length(record_digest) = 32)),
    state TEXT NOT NULL COLLATE BINARY CHECK(state IN ('archive', 'hot', 'retired')),
    block_id INTEGER REFERENCES d10_compact_blocks(block_id),
    record_ordinal INTEGER CHECK(record_ordinal IS NULL OR record_ordinal BETWEEN 0 AND 127),
    PRIMARY KEY(source_key, event_id, revision),
    UNIQUE(source_key, event_digest, revision),
    UNIQUE(block_id, record_ordinal),
    CHECK(
        (state = 'archive' AND record_digest IS NOT NULL AND typeof(record_digest) = 'blob'
         AND length(record_digest) = 32 AND block_id IS NOT NULL AND record_ordinal IS NOT NULL)
        OR
        (state IN ('hot', 'retired') AND record_digest IS NULL AND block_id IS NULL
         AND record_ordinal IS NULL)
    )
) WITHOUT ROWID;
"#;

const TIME_INDEX_SCHEMA: &str = r#"
CREATE TABLE d10_time_index (
    source_key INTEGER NOT NULL REFERENCES d10_sources(source_key),
    observed_at_unix_ns INTEGER NOT NULL
        CHECK(typeof(observed_at_unix_ns) = 'integer' AND observed_at_unix_ns >= 0),
    event_id TEXT NOT NULL COLLATE BINARY
        CHECK(length(CAST(event_id AS BLOB)) BETWEEN 1 AND 256),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 0 AND 4294967295),
    block_id INTEGER NOT NULL REFERENCES d10_compact_blocks(block_id),
    record_ordinal INTEGER NOT NULL CHECK(record_ordinal BETWEEN 0 AND 127),
    PRIMARY KEY(source_key, observed_at_unix_ns, event_id, revision),
    UNIQUE(block_id, record_ordinal)
) WITHOUT ROWID;
"#;

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Result<Self, D10Error> {
        let unique = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from("/tmp/opencode").join(format!(
            "agenturm-d10-{}-{unique}-{label}",
            std::process::id()
        ));
        if path.exists() {
            fs::remove_dir_all(&path).map_err(|_| D10Error::InvalidInput("temp root cleanup"))?;
        }
        fs::create_dir_all(&path).map_err(|_| D10Error::InvalidInput("temp root create"))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct PrototypeStore {
    connection: Connection,
    arm: Arm,
    db_path: PathBuf,
}

fn create_prototype_schema(connection: &Connection, arm: Arm) -> Result<(), D10Error> {
    connection.execute_batch(COMMON_SCHEMA)?;
    connection.execute_batch(replay_index::SCHEMA_FRAGMENT)?;
    match arm {
        Arm::Original => {
            connection.execute_batch(ORIGINAL_SCHEMA)?;
        }
        Arm::LookupOnly | Arm::InlineReplay | Arm::InlineReplayTimeIndex => {
            connection.execute_batch(COMPACT_SCHEMA)?;
            if arm.has_external_lookup() {
                connection.execute_batch(LOOKUP_SCHEMA)?;
            }
            if arm.has_time_index() {
                connection.execute_batch(TIME_INDEX_SCHEMA)?;
            }
        }
        Arm::ExternalInlineReplay => {
            connection.execute_batch(COMPACT_SCHEMA)?;
            connection.execute_batch(EXTERNAL_LOCATOR_SCHEMA)?;
        }
    }
    replay_index::validate_schema(connection)?;
    Ok(())
}

fn setup_store(root: &TempRoot, name: &str, arm: Arm) -> Result<PrototypeStore, D10Error> {
    let db_path = root.path().join(format!("{name}.sqlite"));
    if db_path.exists() {
        fs::remove_file(&db_path).map_err(|_| D10Error::InvalidInput("remove old store"))?;
    }
    let connection = Connection::open(&db_path)?;
    connection.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = DELETE;")?;
    create_prototype_schema(&connection, arm)?;
    for (source_index, source_id) in SOURCES.iter().enumerate() {
        let source_key = (source_index + 1) as i64;
        connection.execute(
            "INSERT INTO d10_sources(source_key, source_id) VALUES (?1, ?2)",
            params![source_key, source_id],
        )?;
        for batch_index in 0..40usize {
            let sequence = (source_index * 40 + batch_index + 1) as i64;
            let end = ((batch_index + 1) * ADMISSION_BATCH_RECORDS).min(TOOL_RECORDS_PER_SOURCE);
            connection.execute(
                "INSERT INTO d10_batches(sequence, source_key, next_cursor) VALUES (?1, ?2, ?3)",
                params![sequence, source_key, end.to_string()],
            )?;
        }
    }
    Ok(PrototypeStore {
        connection,
        arm,
        db_path,
    })
}

fn fixture_grant_handle(
    connection: &Connection,
    source_id: &str,
    session_id: Option<String>,
) -> Result<GrantHandle, D10Error> {
    let captured = Sha256::digest(format!("d10:a01:tool-heavy:{source_id}").as_bytes());
    let fingerprint: [u8; 32] = captured.into();
    let nonce_digest = Sha256::digest(format!("d10:nonce:{source_id}").as_bytes());
    let nonce: [u8; 16] = nonce_digest[..16]
        .try_into()
        .map_err(|_| D10Error::InvalidInput("fixture nonce"))?;
    let extension = ExtensionId::parse(source_id.to_owned())
        .map_err(|_| D10Error::InvalidInput("fixture source extension ID"))?;
    let scope = ContentGrantScope::new(extension, ContentKind::PiMcpDetail, fingerprint);
    persist_grant(connection, &scope, session_id, 1, nonce)
}

fn write_original_plan(connection: &mut Connection, plan: &[PlannedBlock]) -> Result<(), D10Error> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for block in plan {
        let auth = authenticate_persisted_block(
            &transaction,
            block.owner.source_id(),
            block.owner.session_id(),
            block.owner.access_domain(),
            block.grant_binding,
        )?;
        if auth.source_key != block.source_key {
            return Err(D10Error::ScopeDenied);
        }
        let envelopes = block
            .entries
            .iter()
            .map(|entry| entry.envelope_bytes.as_slice())
            .collect::<Vec<_>>();
        let frame = evidence_codec::encode_block(&envelopes)?;
        let decoded = evidence_codec::decode_block(&frame)?;
        let header_digest = original_header_digest(
            &block.owner,
            block.grant_binding,
            block.first_observed_at_unix_ns,
            block.last_observed_at_unix_ns,
            &frame,
        );
        transaction.execute(
            "INSERT INTO d10_orig_blocks
             (block_id, source_key, source_id, session_id, access_domain, grant_binding,
              frame_version, codec_id, checksum, header_digest, record_count,
              uncompressed_len, compressed_len, first_observed_at_unix_ns,
              last_observed_at_unix_ns, archived_at_unix_ns, frame)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                block.block_id,
                block.source_key,
                block.owner.source_id(),
                block.owner.session_id(),
                block.owner.access_domain(),
                block.grant_binding.as_slice(),
                decoded.frame_version,
                decoded.codec_id,
                decoded.checksum.as_slice(),
                header_digest.as_slice(),
                decoded.record_count as i64,
                decoded.uncompressed_len as i64,
                decoded.compressed_len as i64,
                block.first_observed_at_unix_ns as i64,
                block.last_observed_at_unix_ns as i64,
                ARCHIVED_AT_UNIX_NS as i64,
                frame,
            ],
        )?;
        for entry in &block.entries {
            let locator = &entry.locator;
            let LocatorState::Archive {
                block_id,
                record_ordinal,
                record_digest,
            } = locator.state
            else {
                return Err(D10Error::InvalidInput("original locator is not archived"));
            };
            transaction.execute(
                "INSERT INTO d10_orig_locators
                 (source_key, session_id, event_id, revision, history_sequence, event_digest,
                  operation_id, observed_at_unix_ns, worker_id, turn_id, state, block_id,
                  record_ordinal, record_digest)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'archive', ?11, ?12, ?13)",
                params![
                    locator.source_key,
                    locator.session_id,
                    locator.event_id,
                    i64::from(locator.revision),
                    locator.history_sequence as i64,
                    locator.event_digest.as_slice(),
                    locator.operation_id,
                    locator.observed_at_unix_ns as i64,
                    locator.worker_id,
                    locator.turn_id,
                    block_id,
                    i64::from(record_ordinal),
                    record_digest.as_slice(),
                ],
            )?;
        }
    }
    transaction.commit()?;
    Ok(())
}

fn build_full_store(
    root: &TempRoot,
    name: &str,
    arm: Arm,
    records: &[FixtureRecord],
) -> Result<PrototypeStore, D10Error> {
    let mut store = setup_store(root, name, arm)?;
    let mut source_grants = BTreeMap::new();
    for source_id in SOURCES {
        let handle = fixture_grant_handle(&store.connection, source_id, None)?;
        let auth = authenticate_grant(&store.connection, &handle)?;
        source_grants.insert(source_id.to_owned(), auth);
    }
    let plan = build_fixture_plan(records, &source_grants)?;
    if arm == Arm::Original {
        write_original_plan(&mut store.connection, &plan)?;
    } else {
        for source_id in SOURCES {
            let mut source_blocks = Vec::new();
            for block in &plan {
                if block.owner.source_id() != source_id {
                    continue;
                }
                let base_auth = source_grants
                    .get(source_id)
                    .ok_or(D10Error::InvalidInput("missing source grant"))?;
                let auth = base_auth.with_session(block.owner.session_id().map(str::to_owned))?;
                source_blocks.push(encode_compact_block_for_arm(
                    &auth,
                    block.block_id,
                    &block.entries,
                    arm,
                )?);
            }
            if !source_blocks.is_empty() {
                let handle = fixture_grant_handle(&store.connection, source_id, None)?;
                write_compact_blocks(&mut store.connection, arm, &handle, &source_blocks)?;
            }
        }
    }
    Ok(store)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct KeyDigests {
    event_digest: [u8; 32],
    record_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExistingLookupState {
    Archive,
    Hot,
    Retired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ExistingKey {
    event_digest: [u8; 32],
    record_digest: Option<[u8; 32]>,
    state: ExistingLookupState,
    block_id: Option<i64>,
    record_ordinal: Option<u8>,
    history_sequence: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WriteReport {
    pub(crate) inserted_blocks: usize,
    pub(crate) inserted_records: usize,
    pub(crate) replayed_blocks: usize,
    pub(crate) replayed_records: usize,
    pub(crate) hot_records: usize,
    pub(crate) hot_bytes: usize,
}

type ExistingKeyIndex = (
    BTreeMap<(i64, Vec<u8>, u32), ExistingKey>,
    BTreeMap<(i64, [u8; 32], u32), Vec<u8>>,
);

fn locator_map_index_present(connection: &Connection) -> Result<bool, D10Error> {
    let present: i64 = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                       WHERE type = 'table' AND name = 'd14_locator_maps')",
        [],
        |row| row.get(0),
    )?;
    Ok(present != 0)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CandidateLocatorMapEntry {
    pub(crate) source_key: i64,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) event_digest: [u8; 32],
    pub(crate) record_digest: [u8; 32],
    pub(crate) block_id: i64,
    pub(crate) record_ordinal: u8,
    pub(crate) observed_at_unix_ns: i64,
    pub(crate) history_sequence: i64,
}

fn locator_map_digest(
    source_key: i64,
    block_id: i64,
    record_count: usize,
    uncompressed_len: usize,
    frame: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(LOCATOR_MAP_DIGEST_DOMAIN);
    hasher.update(source_key.to_le_bytes());
    hasher.update(block_id.to_le_bytes());
    hasher.update((record_count as u16).to_le_bytes());
    hasher.update((uncompressed_len as u32).to_le_bytes());
    hasher.update(frame);
    hasher.finalize().into()
}

fn encode_candidate_locator_map(
    block: &EncodedCompactBlock,
) -> Result<(Vec<u8>, usize, [u8; 32]), D10Error> {
    if !(1..=COMPACT_MAX_RECORDS).contains(&block.entries.len()) {
        return Err(D10Error::InvalidInput(
            "locator map record count is outside bounds",
        ));
    }
    let mut raw = Vec::new();
    raw.extend_from_slice(&LOCATOR_MAP_MAGIC);
    raw.push(LOCATOR_MAP_VERSION);
    raw.extend_from_slice(&(block.entries.len() as u16).to_le_bytes());
    let mut previous_event_id = Vec::new();
    for (ordinal, entry) in block.entries.iter().enumerate() {
        let locator = &entry.locator;
        let LocatorState::Archive {
            record_ordinal,
            record_digest,
            ..
        } = locator.state
        else {
            return Err(D10Error::InvalidInput("locator map entry is not archived"));
        };
        if usize::from(record_ordinal) != ordinal
            || locator.source_key != block.source_key
            || locator.event_id.is_empty()
            || locator.event_id.len() > MAX_EVENT_ID_BYTES
            || locator.history_sequence == 0
        {
            return Err(D10Error::Corrupt("locator map source/order bounds"));
        }
        let event_id = locator.event_id.as_bytes();
        let prefix_len = previous_event_id
            .iter()
            .zip(event_id)
            .take_while(|(left, right)| left == right)
            .count();
        let suffix = &event_id[prefix_len..];
        raw.push(record_ordinal);
        raw.extend_from_slice(&(prefix_len as u16).to_le_bytes());
        raw.extend_from_slice(&(suffix.len() as u16).to_le_bytes());
        raw.extend_from_slice(suffix);
        raw.extend_from_slice(&locator.revision.to_le_bytes());
        raw.extend_from_slice(&locator.event_digest);
        raw.extend_from_slice(&record_digest);
        raw.extend_from_slice(&locator.observed_at_unix_ns.to_le_bytes());
        raw.extend_from_slice(&locator.history_sequence.to_le_bytes());
        previous_event_id.clear();
        previous_event_id.extend_from_slice(event_id);
    }
    if raw.len() > LOCATOR_MAP_MAX_FRAME_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: raw.len(),
            limit: LOCATOR_MAP_MAX_FRAME_BYTES,
        });
    }
    let uncompressed_len = raw.len();
    let frame = zstd_compress_bounded(&raw)?;
    if frame.len() > LOCATOR_MAP_MAX_FRAME_BYTES {
        return Err(D10Error::BlockTooLarge {
            bytes: frame.len(),
            limit: LOCATOR_MAP_MAX_FRAME_BYTES,
        });
    }
    let digest = locator_map_digest(
        block.source_key,
        block.block_id,
        block.entries.len(),
        uncompressed_len,
        &frame,
    );
    Ok((frame, uncompressed_len, digest))
}

pub(crate) fn load_candidate_locator_map(
    connection: &Connection,
    block_id: i64,
    source_key: i64,
    record_count: i64,
    first_observed_at_unix_ns: i64,
    last_observed_at_unix_ns: i64,
) -> Result<Vec<CandidateLocatorMapEntry>, D10Error> {
    if !(1..=COMPACT_MAX_RECORDS as i64).contains(&record_count)
        || last_observed_at_unix_ns < first_observed_at_unix_ns
    {
        return Err(D10Error::Corrupt("locator map block header bounds"));
    }
    type Row = (i64, i64, i64, Vec<u8>, i64, Option<Vec<u8>>);
    let row: Option<Row> = connection
        .query_row(
            "SELECT source_key, record_count, map_version, map_digest, map_uncompressed_len,
                    CASE WHEN typeof(locator_frame) = 'blob'
                              AND length(locator_frame) BETWEEN 1 AND ?2
                              AND map_uncompressed_len BETWEEN 1 AND ?2
                         THEN locator_frame END
             FROM d14_locator_maps WHERE block_id = ?1",
            params![block_id, LOCATOR_MAP_MAX_FRAME_BYTES as i64],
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
    let Some((stored_source_key, stored_record_count, map_version, digest, declared_len, frame)) =
        row
    else {
        return Err(D10Error::Corrupt("compact block locator map is missing"));
    };
    if stored_record_count != record_count {
        return Err(D10Error::Corrupt(
            "locator map row count differs from compact block header",
        ));
    }
    let frame = frame.ok_or(D10Error::Corrupt("locator map frame bounds"))?;
    let declared_len = usize::try_from(declared_len)
        .map_err(|_| D10Error::Corrupt("locator map length is invalid"))?;
    if stored_source_key != source_key
        || map_version != i64::from(LOCATOR_MAP_VERSION)
        || declared_len == 0
        || declared_len > LOCATOR_MAP_MAX_FRAME_BYTES
        || frame.is_empty()
        || frame.len() > LOCATOR_MAP_MAX_FRAME_BYTES
        || digest.as_slice()
            != locator_map_digest(
                source_key,
                block_id,
                record_count as usize,
                declared_len,
                &frame,
            )
            .as_slice()
    {
        return Err(D10Error::Corrupt("locator map binding or digest mismatch"));
    }
    let raw = zstd_decompress_bounded(&frame, declared_len)?;
    let mut reader = Reader::new(&raw);
    if reader.read_exact(8)? != LOCATOR_MAP_MAGIC {
        return Err(D10Error::Corrupt("locator map magic"));
    }
    if reader.read_u8()? != LOCATOR_MAP_VERSION {
        return Err(D10Error::Corrupt("locator map version"));
    }
    let map_count = usize::from(reader.read_u16()?);
    if map_count != record_count as usize {
        return Err(D10Error::Corrupt("locator map entry count"));
    }
    let mut previous_event_id = Vec::new();
    let mut entries = Vec::with_capacity(map_count);
    for expected_ordinal in 0..map_count {
        let record_ordinal = reader.read_u8()?;
        let prefix_len = usize::from(reader.read_u16()?);
        let suffix_len = usize::from(reader.read_u16()?);
        if usize::from(record_ordinal) != expected_ordinal
            || prefix_len > previous_event_id.len()
            || prefix_len.saturating_add(suffix_len) > MAX_EVENT_ID_BYTES
        {
            return Err(D10Error::Corrupt("locator map ordinal or event prefix"));
        }
        let suffix = reader.read_exact(suffix_len)?;
        let mut event_bytes = previous_event_id[..prefix_len].to_vec();
        event_bytes.extend_from_slice(suffix);
        if event_bytes.is_empty() || event_bytes.len() > MAX_EVENT_ID_BYTES {
            return Err(D10Error::Corrupt("locator map event id bounds"));
        }
        let event_id = String::from_utf8(event_bytes.clone())
            .map_err(|_| D10Error::Corrupt("locator map event id utf8"))?;
        let revision = reader.read_u32()?;
        let event_digest: [u8; 32] = reader
            .read_exact(32)?
            .try_into()
            .map_err(|_| D10Error::Truncated)?;
        let record_digest: [u8; 32] = reader
            .read_exact(32)?
            .try_into()
            .map_err(|_| D10Error::Truncated)?;
        let observed_at_unix_ns = i64::try_from(reader.read_u64()?)
            .map_err(|_| D10Error::Corrupt("locator map observed time overflow"))?;
        let history_sequence = i64::try_from(reader.read_u64()?)
            .map_err(|_| D10Error::Corrupt("locator map history sequence overflow"))?;
        if observed_at_unix_ns < first_observed_at_unix_ns
            || observed_at_unix_ns > last_observed_at_unix_ns
            || history_sequence <= 0
        {
            return Err(D10Error::Corrupt("locator map entry bounds"));
        }
        entries.push(CandidateLocatorMapEntry {
            source_key,
            event_id,
            revision,
            event_digest,
            record_digest,
            block_id,
            record_ordinal,
            observed_at_unix_ns,
            history_sequence,
        });
        previous_event_id = event_bytes;
    }
    if reader.remaining() != 0 {
        return Err(D10Error::TrailingData);
    }
    Ok(entries)
}

/// Load candidate exact keys from the persisted external locator maps without
/// decoding existing blocks. The maps are metadata only: they allow unrelated
/// authorized owners to compact and conflict-check without touching revoked
/// block content. Structural completeness is checked fail-closed against the
/// persisted block headers.
fn load_candidate_locator_index(connection: &Connection) -> Result<ExistingKeyIndex, D10Error> {
    let mut block_info: BTreeMap<i64, (i64, i64, i64, i64)> = BTreeMap::new();
    {
        let mut statement = connection.prepare(
            "SELECT block_id, source_key, record_count, first_observed_at_unix_ns,
                    last_observed_at_unix_ns
             FROM d10_compact_blocks ORDER BY block_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (block_id, source_key, record_count, first_observed, last_observed) = row?;
            if !(1..=128).contains(&record_count)
                || last_observed < first_observed
                || block_info
                    .insert(
                        block_id,
                        (source_key, record_count, first_observed, last_observed),
                    )
                    .is_some()
            {
                return Err(D10Error::Corrupt("locator map block header"));
            }
        }
    }
    let map_count: i64 =
        connection.query_row("SELECT COUNT(*) FROM d14_locator_maps", [], |row| {
            row.get(0)
        })?;
    if usize::try_from(map_count).ok() != Some(block_info.len()) {
        return Err(D10Error::Corrupt(
            "locator map count differs from block count",
        ));
    }
    let mut keys = BTreeMap::new();
    let mut digests = BTreeMap::new();
    for (block_id, (source_key, record_count, first_observed, last_observed)) in &block_info {
        let entries = load_candidate_locator_map(
            connection,
            *block_id,
            *source_key,
            *record_count,
            *first_observed,
            *last_observed,
        )?;
        if entries.len() as i64 != *record_count {
            return Err(D10Error::Corrupt("locator map incomplete block"));
        }
        for entry in entries {
            if entry.source_key != *source_key || entry.block_id != *block_id {
                return Err(D10Error::Corrupt("locator map owner binding mismatch"));
            }
            let event_bytes = entry.event_id.as_bytes().to_vec();
            let key = (*source_key, event_bytes.clone(), entry.revision);
            if keys
                .insert(
                    key,
                    ExistingKey {
                        event_digest: entry.event_digest,
                        record_digest: Some(entry.record_digest),
                        state: ExistingLookupState::Archive,
                        block_id: Some(*block_id),
                        record_ordinal: Some(entry.record_ordinal),
                        history_sequence: Some(entry.history_sequence),
                    },
                )
                .is_some()
            {
                return Err(D10Error::Corrupt("locator map duplicate key"));
            }
            let digest_key = (*source_key, entry.event_digest, entry.revision);
            if let Some(existing_event) = digests.insert(digest_key, event_bytes.clone())
                && existing_event != event_bytes
            {
                return Err(D10Error::Corrupt("locator map digest conflict"));
            }
        }
    }
    Ok((keys, digests))
}

fn load_existing_key_index(
    connection: &Connection,
    arm: Arm,
    candidate_locator_map: bool,
) -> Result<ExistingKeyIndex, D10Error> {
    let mut keys = BTreeMap::new();
    let mut digests = BTreeMap::new();
    if arm.has_external_lookup() {
        let mut statement = connection.prepare(
            "SELECT source_key, event_id, revision, event_digest, record_digest, state
             FROM d10_lookup_replay",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, Option<Vec<u8>>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (source_key, event_id, revision, event_digest, record_digest, state) = row?;
            let event_digest: [u8; 32] = event_digest
                .try_into()
                .map_err(|_| D10Error::Corrupt("lookup event digest length"))?;
            let (state, record_digest) = match state.as_str() {
                "archive" => (
                    ExistingLookupState::Archive,
                    Some(
                        record_digest
                            .ok_or(D10Error::Corrupt("lookup archive record digest missing"))?
                            .try_into()
                            .map_err(|_| D10Error::Corrupt("lookup record digest length"))?,
                    ),
                ),
                "hot" => {
                    if record_digest.is_some() {
                        return Err(D10Error::Corrupt("lookup hot row retains record digest"));
                    }
                    (ExistingLookupState::Hot, None)
                }
                "retired" => {
                    if record_digest.is_some() {
                        return Err(D10Error::Corrupt(
                            "lookup retired row retains record digest",
                        ));
                    }
                    (ExistingLookupState::Retired, None)
                }
                _ => return Err(D10Error::Corrupt("lookup state")),
            };
            let revision =
                u32::try_from(revision).map_err(|_| D10Error::Corrupt("lookup revision"))?;
            keys.insert(
                (source_key, event_id.as_bytes().to_vec(), revision),
                ExistingKey {
                    event_digest,
                    record_digest,
                    state,
                    block_id: None,
                    record_ordinal: None,
                    history_sequence: None,
                },
            );
            digests.insert(
                (source_key, event_digest, revision),
                event_id.as_bytes().to_vec(),
            );
        }
    } else if candidate_locator_map {
        return load_candidate_locator_index(connection);
    } else {
        let mut statement =
            connection.prepare("SELECT block_id FROM d10_compact_blocks ORDER BY block_id")?;
        let block_ids = statement
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for block_id in block_ids {
            let decoded = read_compact_block_persisted(connection, block_id)?;
            for entry in decoded.entries {
                let LocatorState::Archive {
                    block_id,
                    record_ordinal,
                    record_digest,
                } = entry.locator.state
                else {
                    return Err(D10Error::Corrupt("decoded entry is not archive"));
                };
                let key = (
                    entry.locator.source_key,
                    entry.locator.event_id.as_bytes().to_vec(),
                    entry.locator.revision,
                );
                keys.insert(
                    key,
                    ExistingKey {
                        event_digest: entry.locator.event_digest,
                        record_digest: Some(record_digest),
                        state: ExistingLookupState::Archive,
                        block_id: Some(block_id),
                        record_ordinal: Some(record_ordinal),
                        history_sequence: Some(
                            i64::try_from(entry.locator.history_sequence).map_err(|_| {
                                D10Error::Corrupt("decoded locator history sequence")
                            })?,
                        ),
                    },
                );
                digests.insert(
                    (
                        entry.locator.source_key,
                        entry.locator.event_digest,
                        entry.locator.revision,
                    ),
                    entry.locator.event_id.as_bytes().to_vec(),
                );
            }
        }
    }
    Ok((keys, digests))
}

fn insert_candidate_locator_map(
    connection: &Connection,
    block: &EncodedCompactBlock,
) -> Result<(), D10Error> {
    if block.flags != FLAG_EXTERNAL_INLINE_REPLAY || block.record_count != block.entries.len() {
        return Err(D10Error::InvalidInput("candidate locator map block shape"));
    }
    let (locator_frame, map_uncompressed_len, map_digest) = encode_candidate_locator_map(block)?;
    connection.execute(
        "INSERT INTO d14_locator_maps
         (block_id, source_key, record_count, map_version, map_uncompressed_len,
          map_digest, locator_frame)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            block.block_id,
            block.source_key,
            block.record_count as i64,
            i64::from(LOCATOR_MAP_VERSION),
            map_uncompressed_len as i64,
            map_digest.as_slice(),
            locator_frame,
        ],
    )?;
    Ok(())
}

pub(crate) fn write_compact_blocks(
    connection: &mut Connection,
    arm: Arm,
    grant: &GrantHandle,
    blocks: &[EncodedCompactBlock],
) -> Result<WriteReport, D10Error> {
    if !arm.is_compact() {
        return Err(D10Error::InvalidInput(
            "compact writer requires a compact arm",
        ));
    }
    let base_auth = authenticate_grant(connection, grant)?;
    for block in blocks {
        if block.source_key != base_auth.source_key
            || block.owner.source_id() != base_auth.source_id
            || block.owner.access_domain() != base_auth.access_domain
            || block.grant_binding != base_auth.grant_binding
            || block.flags != arm.compact_flag()
        {
            return Err(D10Error::ScopeDenied);
        }
        let session_auth = base_auth.with_session(block.owner.session_id().map(str::to_owned))?;
        let decoded = decode_compact_frame(&session_auth, block.block_id, &block.frame)?;
        if decoded.block_id != block.block_id
            || decoded.source_key != block.source_key
            || decoded.owner != block.owner
            || decoded.grant_binding != block.grant_binding
            || decoded.flags != block.flags
            || decoded.metadata_version != block.metadata_version
            || decoded.record_count != block.record_count
            || decoded.uncompressed_len != block.uncompressed_len
            || decoded.compressed_len != block.compressed_len
            || decoded.header_len != block.header_len
            || decoded.payload_sha256 != block.payload_sha256
            || decoded.header_digest != block.header_digest
            || decoded.first_observed_at_unix_ns != block.first_observed_at_unix_ns
            || decoded.last_observed_at_unix_ns != block.last_observed_at_unix_ns
            || decoded.metadata_len != block.metadata_len
            || decoded.records_len != block.records_len
            || decoded.layout != block.layout
            || decoded.entries != block.entries
        {
            return Err(D10Error::Corrupt(
                "encoded block fields differ from decoded frame",
            ));
        }
    }
    // Test-only pause seam after preflight auth, before the Immediate write
    // transaction takes the lock and re-authenticates the grant.
    crate::v2_d14_candidate::d08r_fault_point("compact-before-transaction");
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Revocation can race between the preflight authentication and the writer
    // transaction. Re-authenticate after taking the write lock so revocation
    // committed before this transaction is linearized before any block write.
    let tx_auth = authenticate_grant(&transaction, grant)?;
    if tx_auth.source_key != base_auth.source_key
        || tx_auth.owner.source_id() != base_auth.owner.source_id()
        || tx_auth.owner.access_domain() != base_auth.owner.access_domain()
        || tx_auth.grant_binding != base_auth.grant_binding
        || tx_auth.owner.session_id() != base_auth.owner.session_id()
    {
        return Err(D10Error::GrantChanged);
    }
    let locator_map_index = if arm.has_external_locator_map() {
        if !locator_map_index_present(&transaction)? {
            return Err(D10Error::Corrupt("external locator map table is missing"));
        }
        true
    } else {
        false
    };
    let (existing_keys, existing_digests) =
        load_existing_key_index(&transaction, arm, locator_map_index)?;
    let mut incoming_keys: BTreeMap<(i64, Vec<u8>, u32), KeyDigests> = BTreeMap::new();
    let mut incoming_digests: BTreeMap<(i64, [u8; 32], u32), Vec<u8>> = BTreeMap::new();
    let mut hot_transitions: BTreeSet<(i64, Vec<u8>, u32)> = BTreeSet::new();
    let mut report = WriteReport::default();
    for block in blocks {
        let mut replay_count = 0usize;
        for entry in &block.entries {
            ensure_batch_exists(
                &transaction,
                entry.locator.source_key,
                entry.locator.history_sequence,
            )?;
            let LocatorState::Archive { record_digest, .. } = entry.locator.state else {
                return Err(D10Error::InvalidInput("write entry is not archive"));
            };
            let key = (
                entry.locator.source_key,
                entry.locator.event_id.as_bytes().to_vec(),
                entry.locator.revision,
            );
            let digest_key = (
                entry.locator.source_key,
                entry.locator.event_digest,
                entry.locator.revision,
            );
            let digest = KeyDigests {
                event_digest: entry.locator.event_digest,
                record_digest,
            };
            if incoming_keys.contains_key(&key) {
                return Err(D10Error::DuplicateInBatch);
            }
            if let Some(existing_event) = incoming_digests.get(&digest_key)
                && existing_event != &key.1
            {
                return Err(D10Error::ExternalBytesConflict);
            }
            match existing_keys.get(&key) {
                Some(existing) => {
                    if existing.event_digest != digest.event_digest {
                        return Err(D10Error::KeyConflict);
                    }
                    match existing.state {
                        ExistingLookupState::Archive => {
                            if existing.record_digest != Some(digest.record_digest) {
                                return Err(D10Error::KeyConflict);
                            }
                            replay_count += 1;
                        }
                        ExistingLookupState::Hot => {
                            hot_transitions.insert(key.clone());
                        }
                        ExistingLookupState::Retired => return Err(D10Error::KeyConflict),
                    }
                }
                None => {
                    if let Some(existing_event) = existing_digests.get(&digest_key)
                        && existing_event != &key.1
                    {
                        return Err(D10Error::ExternalBytesConflict);
                    }
                }
            }
            incoming_keys.insert(key, digest);
            incoming_digests.insert(digest_key, entry.locator.event_id.as_bytes().to_vec());
        }
        if replay_count == block.entries.len() {
            report.replayed_blocks += 1;
            report.replayed_records += replay_count;
            continue;
        }
        if replay_count != 0 {
            return Err(D10Error::PartialReplay);
        }
        transaction.execute(
            "INSERT INTO d10_compact_blocks
             (block_id, source_key, source_id, session_id, access_domain, grant_binding,
              metadata_version, frame_version, codec_id, flags, record_count,
              uncompressed_len, compressed_len, header_len, first_observed_at_unix_ns,
              last_observed_at_unix_ns, archived_at_unix_ns, payload_sha256,
              header_digest, frame)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                block.block_id,
                block.source_key,
                block.owner.source_id(),
                block.owner.session_id(),
                block.owner.access_domain(),
                block.grant_binding.as_slice(),
                i64::from(block.metadata_version),
                i64::from(COMPACT_VERSION),
                i64::from(COMPACT_CODEC),
                i64::from(block.flags),
                block.record_count as i64,
                block.uncompressed_len as i64,
                block.compressed_len as i64,
                block.header_len as i64,
                block.first_observed_at_unix_ns as i64,
                block.last_observed_at_unix_ns as i64,
                ARCHIVED_AT_UNIX_NS as i64,
                block.payload_sha256.as_slice(),
                block.header_digest.as_slice(),
                block.frame,
            ],
        )?;
        if locator_map_index {
            insert_candidate_locator_map(&transaction, block)?;
        }
        for entry in &block.entries {
            let locator = &entry.locator;
            let LocatorState::Archive {
                record_ordinal,
                record_digest,
                ..
            } = locator.state
            else {
                return Err(D10Error::InvalidInput("write entry is not archive"));
            };
            if arm.has_external_lookup() {
                let key = (
                    locator.source_key,
                    locator.event_id.as_bytes().to_vec(),
                    locator.revision,
                );
                if hot_transitions.contains(&key) {
                    let changed = transaction.execute(
                        "UPDATE d10_lookup_replay
                         SET record_digest = ?4, state = 'archive', block_id = ?5,
                             record_ordinal = ?6
                         WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
                           AND state = 'hot' AND event_digest = ?7",
                        params![
                            locator.source_key,
                            locator.event_id,
                            i64::from(locator.revision),
                            record_digest.as_slice(),
                            block.block_id,
                            i64::from(record_ordinal),
                            locator.event_digest.as_slice(),
                        ],
                    )?;
                    if changed != 1 {
                        return Err(D10Error::Corrupt("hot lookup transition missing"));
                    }
                } else {
                    transaction.execute(
                        "INSERT INTO d10_lookup_replay
                         (source_key, event_id, revision, event_digest, record_digest, state,
                          block_id, record_ordinal)
                         VALUES (?1, ?2, ?3, ?4, ?5, 'archive', ?6, ?7)",
                        params![
                            locator.source_key,
                            locator.event_id,
                            i64::from(locator.revision),
                            locator.event_digest.as_slice(),
                            record_digest.as_slice(),
                            block.block_id,
                            i64::from(record_ordinal),
                        ],
                    )?;
                }
            }
            if arm.has_time_index() {
                transaction.execute(
                    "INSERT INTO d10_time_index
                     (source_key, observed_at_unix_ns, event_id, revision, block_id,
                      record_ordinal)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        locator.source_key,
                        locator.observed_at_unix_ns as i64,
                        locator.event_id,
                        i64::from(locator.revision),
                        block.block_id,
                        i64::from(record_ordinal),
                    ],
                )?;
            }
        }
        report.inserted_blocks += 1;
        report.inserted_records += block.entries.len();
    }
    transaction.commit()?;
    Ok(report)
}

/// Admit hot-retained oversized records into the persisted lookup table for
/// the lookup-only arm. A hot row keeps the exact key (`source_key`, event_id,
/// revision) and event digest, with all archive fields `NULL`; it carries no
/// archive block or slot and does not consume the compact block cap. `hot_bytes`
/// counts the retained envelope bytes. A later compact write transitions a
/// matching `hot` row to `archive` only when its event digest matches; differing
/// digests, retired rows, or archive rows are `KeyConflict`. For arms without
/// `d10_lookup_replay` (original, inline replay, inline replay + time index) the
/// hot records and count remain caller-owned; no persisted hot lookup row is
/// available in this prototype.
pub(crate) fn write_hot_records(
    connection: &mut Connection,
    arm: Arm,
    grant: &GrantHandle,
    records: &[HotOversizedRecord],
) -> Result<WriteReport, D10Error> {
    if !arm.has_external_lookup() {
        return Err(D10Error::InvalidInput(
            "persisted hot admission requires the lookup-only arm",
        ));
    }
    let auth = authenticate_grant(connection, grant)?;
    for record in records {
        if record.source_key != auth.source_key {
            return Err(D10Error::ScopeDenied);
        }
        validate_text_field("event_id", &record.event_id, MAX_EVENT_ID_BYTES, true)?;
        let envelope = EvidenceEnvelopeV4::decode(&record.envelope_bytes)
            .map_err(|_| D10Error::Corrupt("hot record envelope does not decode"))?;
        if envelope.event_id != record.event_id
            || envelope.revision != record.revision
            || envelope.event_digest != record.event_digest
            || sha256(&envelope.payload) != record.event_digest
        {
            return Err(D10Error::Corrupt(
                "hot record envelope differs from retained key",
            ));
        }
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut report = WriteReport::default();
    let mut seen_keys: BTreeSet<(i64, Vec<u8>, u32)> = BTreeSet::new();
    let mut seen_digests: BTreeMap<(i64, [u8; 32], u32), Vec<u8>> = BTreeMap::new();
    for record in records {
        let key = (
            record.source_key,
            record.event_id.as_bytes().to_vec(),
            record.revision,
        );
        let digest_key = (record.source_key, record.event_digest, record.revision);
        if !seen_keys.insert(key.clone()) {
            return Err(D10Error::DuplicateInBatch);
        }
        if let Some(existing_event) = seen_digests.get(&digest_key)
            && existing_event != &key.1
        {
            return Err(D10Error::ExternalBytesConflict);
        }
        seen_digests.insert(digest_key, key.1.clone());
        let existing = transaction
            .query_row(
                "SELECT event_digest, state
                 FROM d10_lookup_replay
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![
                    record.source_key,
                    record.event_id,
                    i64::from(record.revision)
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((existing_digest, state)) = existing {
            let existing_digest: [u8; 32] = existing_digest
                .try_into()
                .map_err(|_| D10Error::Corrupt("lookup event digest length"))?;
            if existing_digest != record.event_digest || state != "hot" {
                return Err(D10Error::KeyConflict);
            }
            continue;
        }
        let conflicting_digest: Option<String> = transaction
            .query_row(
                "SELECT event_id
                 FROM d10_lookup_replay
                 WHERE source_key = ?1 AND event_digest = ?2 AND revision = ?3",
                params![
                    record.source_key,
                    record.event_digest.as_slice(),
                    i64::from(record.revision)
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing_event) = conflicting_digest
            && existing_event.as_bytes() != key.1.as_slice()
        {
            return Err(D10Error::ExternalBytesConflict);
        }
        transaction.execute(
            "INSERT INTO d10_lookup_replay
             (source_key, event_id, revision, event_digest, record_digest, state,
              block_id, record_ordinal)
             VALUES (?1, ?2, ?3, ?4, NULL, 'hot', NULL, NULL)",
            params![
                record.source_key,
                record.event_id,
                i64::from(record.revision),
                record.event_digest.as_slice(),
            ],
        )?;
        report.hot_records += 1;
        report.hot_bytes += record.envelope_bytes.len();
    }
    transaction.commit()?;
    Ok(report)
}

fn ensure_expected_schema(connection: &Connection, arm: Arm) -> Result<(), D10Error> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema WHERE name IS NOT NULL AND type IN ('table', 'index')",
    )?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut expected = vec![
        "d10_sources",
        "d10_batches",
        "d10_grants",
        "d10_grants_by_source_kind",
        "agenturm_v3_replay_blocks",
        "agenturm_v3_replay_overflow",
        "agenturm_v3_replay_manifest",
    ];
    match arm {
        Arm::Original => expected.extend([
            "d10_orig_blocks",
            "d10_orig_blocks_by_owner",
            "d10_orig_locators",
            "d10_orig_locators_by_sequence",
            "d10_orig_locators_owner_time",
        ]),
        Arm::LookupOnly | Arm::InlineReplay | Arm::InlineReplayTimeIndex => {
            expected.extend(["d10_compact_blocks", "d10_compact_blocks_by_owner_time"]);
            if arm.has_external_lookup() {
                expected.push("d10_lookup_replay");
            }
            if arm.has_time_index() {
                expected.push("d10_time_index");
            }
        }
        Arm::ExternalInlineReplay => {
            expected.extend([
                "d10_compact_blocks",
                "d10_compact_blocks_by_owner_time",
                "d14_locator_maps",
            ]);
        }
    }
    for name in expected {
        if !names.contains(name) {
            return Err(D10Error::SchemaMismatch);
        }
    }
    replay_index::validate_schema(connection)?;
    Ok(())
}

fn ensure_batch_exists(
    connection: &Connection,
    source_key: i64,
    history_sequence: u64,
) -> Result<(), D10Error> {
    let exists: Option<i64> = connection
        .query_row(
            "SELECT 1 FROM d10_batches WHERE source_key = ?1 AND sequence = ?2",
            params![source_key, history_sequence as i64],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(D10Error::Corrupt(
            "locator references a missing batch sequence",
        ));
    }
    Ok(())
}

fn load_original_locators(connection: &Connection) -> Result<Vec<ObservationLocator>, D10Error> {
    let mut statement = connection.prepare(
        "SELECT source_key, session_id, event_id, revision, history_sequence, event_digest,
                operation_id, observed_at_unix_ns, worker_id, turn_id, state, block_id,
                record_ordinal, record_digest
         FROM d10_orig_locators
         ORDER BY source_key, event_id COLLATE BINARY, revision",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, Vec<u8>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
            row.get::<_, String>(10)?,
            row.get::<_, Option<i64>>(11)?,
            row.get::<_, Option<i64>>(12)?,
            row.get::<_, Option<Vec<u8>>>(13)?,
        ))
    })?;
    let mut locators = Vec::new();
    for row in rows {
        let (
            source_key,
            session_id,
            event_id,
            revision,
            history_sequence,
            event_digest,
            operation_id,
            observed_at_unix_ns,
            worker_id,
            turn_id,
            state_name,
            block_id,
            record_ordinal,
            record_digest,
        ) = row?;
        let event_digest: [u8; 32] = event_digest
            .try_into()
            .map_err(|_| D10Error::Corrupt("original event digest length"))?;
        let state = match state_name.as_str() {
            "archive" => {
                let digest: [u8; 32] = record_digest
                    .ok_or(D10Error::Corrupt("archive locator missing record digest"))?
                    .try_into()
                    .map_err(|_| D10Error::Corrupt("archive record digest length"))?;
                LocatorState::Archive {
                    block_id: block_id.ok_or(D10Error::Corrupt("archive locator missing block"))?,
                    record_ordinal: u8::try_from(
                        record_ordinal
                            .ok_or(D10Error::Corrupt("archive locator missing ordinal"))?,
                    )
                    .map_err(|_| D10Error::Corrupt("archive locator ordinal range"))?,
                    record_digest: digest,
                }
            }
            "hot" => LocatorState::Hot,
            "retired" => LocatorState::Retired,
            _ => return Err(D10Error::Corrupt("unknown locator state")),
        };
        let locator = ObservationLocator {
            source_key,
            session_id,
            event_id,
            revision: u32::try_from(revision)
                .map_err(|_| D10Error::Corrupt("original revision range"))?,
            history_sequence: u64::try_from(history_sequence)
                .map_err(|_| D10Error::Corrupt("original history sequence range"))?,
            event_digest,
            operation_id,
            observed_at_unix_ns: u64::try_from(observed_at_unix_ns)
                .map_err(|_| D10Error::Corrupt("original observed time range"))?,
            worker_id,
            turn_id,
            state,
        };
        validate_locator(&locator)?;
        ensure_batch_exists(connection, locator.source_key, locator.history_sequence)?;
        locators.push(locator);
    }
    Ok(locators)
}

fn index_key_and_digest(
    keys: &mut BTreeMap<(i64, Vec<u8>, u32), KeyDigests>,
    digests: &mut BTreeMap<(i64, [u8; 32], u32), Vec<u8>>,
    locator: &ObservationLocator,
    record_digest: [u8; 32],
) -> Result<(), D10Error> {
    let key = (
        locator.source_key,
        locator.event_id.as_bytes().to_vec(),
        locator.revision,
    );
    if keys
        .insert(
            key.clone(),
            KeyDigests {
                event_digest: locator.event_digest,
                record_digest,
            },
        )
        .is_some()
    {
        return Err(D10Error::KeyConflict);
    }
    if digests
        .insert(
            (locator.source_key, locator.event_digest, locator.revision),
            key.1,
        )
        .is_some()
    {
        return Err(D10Error::ExternalBytesConflict);
    }
    Ok(())
}

fn verify_envelope_matches_locator(
    envelope_bytes: &[u8],
    locator: &ObservationLocator,
    record_digest: [u8; 32],
) -> Result<(), D10Error> {
    if sha256(envelope_bytes) != record_digest {
        return Err(D10Error::Corrupt(
            "stored record digest differs from envelope bytes",
        ));
    }
    let envelope = EvidenceEnvelopeV4::decode(envelope_bytes)
        .map_err(|_| D10Error::Corrupt("stored envelope bytes do not decode"))?;
    if envelope.history_sequence != locator.history_sequence
        || envelope.observed_at_unix_ns != locator.observed_at_unix_ns
        || envelope.event_id != locator.event_id
        || envelope.revision != locator.revision
        || envelope.event_digest != locator.event_digest
        || envelope.worker_id != locator.worker_id
        || envelope.turn_id != locator.turn_id
        || envelope.operation_id != locator.operation_id
    {
        return Err(D10Error::Corrupt(
            "stored envelope differs from locator metadata",
        ));
    }
    if sha256(&envelope.payload) != locator.event_digest {
        return Err(D10Error::Corrupt(
            "stored external event bytes digest mismatch",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ValidationSummary {
    blocks: usize,
    records: usize,
    replayed_records: usize,
}

fn validate_original(connection: &Connection) -> Result<ValidationSummary, D10Error> {
    let locators = load_original_locators(connection)?;
    let mut archived_slots: BTreeMap<(i64, u8), ObservationLocator> = BTreeMap::new();
    let mut keys = BTreeMap::new();
    let mut digests = BTreeMap::new();
    let mut archived_records = 0usize;
    for locator in &locators {
        if let LocatorState::Archive {
            block_id,
            record_ordinal,
            record_digest,
        } = locator.state
        {
            if archived_slots
                .insert((block_id, record_ordinal), locator.clone())
                .is_some()
            {
                return Err(D10Error::InvalidSlot);
            }
            index_key_and_digest(&mut keys, &mut digests, locator, record_digest)?;
            archived_records += 1;
        }
    }
    let mut statement = connection.prepare(
        "SELECT block_id, source_key, source_id, session_id, access_domain, grant_binding,
                first_observed_at_unix_ns, last_observed_at_unix_ns
         FROM d10_orig_blocks ORDER BY block_id",
    )?;
    let block_headers = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Vec<u8>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut matched_slots = 0usize;
    let mut matched_blocks = 0usize;
    for (
        block_id,
        source_key,
        source_id,
        session_id,
        access_domain,
        binding_bytes,
        stored_first,
        stored_last,
    ) in block_headers
    {
        let binding: [u8; 32] = binding_bytes
            .try_into()
            .map_err(|_| D10Error::Corrupt("original block binding length"))?;
        let auth = authenticate_persisted_block(
            connection,
            &source_id,
            session_id.as_deref(),
            &access_domain,
            binding,
        )?;
        if auth.source_key != source_key {
            return Err(D10Error::Corrupt(
                "original block source key differs from grant",
            ));
        }
        let decoded = read_original_block_by_id_auth(connection, &auth, block_id)?;
        let mut first = u64::MAX;
        let mut last = 0u64;
        for (ordinal, record_bytes) in decoded.records.iter().enumerate() {
            let ordinal_u8 = u8::try_from(ordinal)
                .map_err(|_| D10Error::Corrupt("original ordinal exceeds 127"))?;
            let locator = archived_slots
                .get(&(block_id, ordinal_u8))
                .ok_or(D10Error::Corrupt("original block slot has no locator"))?;
            let LocatorState::Archive {
                block_id: locator_block_id,
                record_ordinal: locator_ordinal,
                record_digest,
            } = locator.state
            else {
                return Err(D10Error::Corrupt("archived locator has nonarchive state"));
            };
            if locator.source_key != source_key
                || locator.session_id != session_id
                || locator_block_id != block_id
                || locator_ordinal != ordinal_u8
            {
                return Err(D10Error::Corrupt("original slot ownership differs"));
            }
            verify_envelope_matches_locator(record_bytes, locator, record_digest)?;
            if locator.history_sequence == 0 {
                return Err(D10Error::Corrupt("original history sequence is zero"));
            }
            first = first.min(locator.observed_at_unix_ns);
            last = last.max(locator.observed_at_unix_ns);
            matched_slots += 1;
        }
        if matched_slots == 0 && !decoded.records.is_empty() {
            return Err(D10Error::Corrupt("original block empty slot accounting"));
        }
        if first != stored_first as u64 || last != stored_last as u64 {
            return Err(D10Error::Corrupt(
                "original block time range differs from locators",
            ));
        }
        matched_blocks += 1;
    }
    if matched_blocks == 0 && !locators.is_empty() {
        return Err(D10Error::Corrupt("original locators have no blocks"));
    }
    if matched_slots != archived_records {
        return Err(D10Error::Corrupt(
            "original locator count differs from decoded slots",
        ));
    }
    Ok(ValidationSummary {
        blocks: matched_blocks,
        records: archived_records,
        replayed_records: 0,
    })
}

fn validate_compact(connection: &Connection, arm: Arm) -> Result<ValidationSummary, D10Error> {
    let mut statement =
        connection.prepare("SELECT block_id FROM d10_compact_blocks ORDER BY block_id")?;
    let block_ids = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut keys = BTreeMap::new();
    let mut digests = BTreeMap::new();
    let mut decoded_by_key: BTreeMap<(i64, Vec<u8>, u32), KeyDigests> = BTreeMap::new();
    let mut decoded_slots: BTreeMap<(i64, u8), ObservationLocator> = BTreeMap::new();
    let mut total_records = 0usize;
    for block_id in &block_ids {
        let decoded = read_compact_block_persisted(connection, *block_id)?;
        let expected_flags = arm.compact_flag();
        if decoded.flags != expected_flags {
            return Err(D10Error::Corrupt(
                "compact block replay flag differs from arm",
            ));
        }
        for entry in &decoded.entries {
            validate_locator(&entry.locator)?;
            ensure_batch_exists(
                connection,
                entry.locator.source_key,
                entry.locator.history_sequence,
            )?;
            let LocatorState::Archive { record_digest, .. } = entry.locator.state else {
                return Err(D10Error::Corrupt("compact entry is not archived"));
            };
            index_key_and_digest(&mut keys, &mut digests, &entry.locator, record_digest)?;
            let key = (
                entry.locator.source_key,
                entry.locator.event_id.as_bytes().to_vec(),
                entry.locator.revision,
            );
            decoded_by_key.insert(
                key,
                KeyDigests {
                    event_digest: entry.locator.event_digest,
                    record_digest,
                },
            );
            let LocatorState::Archive {
                block_id: slot_block,
                record_ordinal,
                ..
            } = entry.locator.state
            else {
                return Err(D10Error::Corrupt("compact slot state"));
            };
            if decoded_slots
                .insert((slot_block, record_ordinal), entry.locator.clone())
                .is_some()
            {
                return Err(D10Error::InvalidSlot);
            }
            total_records += 1;
        }
    }
    if arm.has_external_lookup() {
        let mut lookup_statement = connection.prepare(
            "SELECT source_key, event_id, revision, event_digest, record_digest, state,
                    block_id, record_ordinal
             FROM d10_lookup_replay",
        )?;
        let lookup_rows = lookup_statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Option<Vec<u8>>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut matched = 0usize;
        for row in lookup_rows {
            let (
                source_key,
                event_id,
                revision,
                event_digest,
                record_digest,
                state,
                block_id,
                ordinal,
            ) = row;
            let revision =
                u32::try_from(revision).map_err(|_| D10Error::Corrupt("lookup revision range"))?;
            let event_digest: [u8; 32] = event_digest
                .try_into()
                .map_err(|_| D10Error::Corrupt("lookup event digest length"))?;
            let key = (source_key, event_id.as_bytes().to_vec(), revision);
            match state.as_str() {
                "archive" => {
                    let record_digest: [u8; 32] = record_digest
                        .ok_or(D10Error::Corrupt(
                            "lookup archive row missing record digest",
                        ))?
                        .try_into()
                        .map_err(|_| D10Error::Corrupt("lookup record digest length"))?;
                    let block_id =
                        block_id.ok_or(D10Error::Corrupt("lookup archive row missing block"))?;
                    let ordinal = u8::try_from(
                        ordinal.ok_or(D10Error::Corrupt("lookup archive row missing ordinal"))?,
                    )
                    .map_err(|_| D10Error::Corrupt("lookup archive ordinal range"))?;
                    let expected = decoded_by_key
                        .get(&key)
                        .ok_or(D10Error::Corrupt("lookup row has no decoded block record"))?;
                    let slot = decoded_slots
                        .get(&(block_id, ordinal))
                        .ok_or(D10Error::Corrupt("lookup slot missing in decoded blocks"))?;
                    if expected.event_digest != event_digest
                        || expected.record_digest != record_digest
                        || slot.event_id.as_bytes() != key.1.as_slice()
                        || slot.revision != revision
                    {
                        return Err(D10Error::Corrupt("lookup row differs from decoded block"));
                    }
                    matched += 1;
                }
                "hot" | "retired" => {
                    if record_digest.is_some() || block_id.is_some() || ordinal.is_some() {
                        return Err(D10Error::Corrupt(
                            "nonarchive lookup row retains archive fields",
                        ));
                    }
                }
                _ => return Err(D10Error::Corrupt("lookup state")),
            }
        }
        if matched != total_records {
            return Err(D10Error::Corrupt(
                "lookup archive row count differs from decoded records",
            ));
        }
    } else {
        let lookup_table_count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'd10_lookup_replay'",
            [],
            |row| row.get(0),
        )?;
        if lookup_table_count != 0 {
            return Err(D10Error::SchemaMismatch);
        }
    }
    if arm.has_time_index() {
        let mut time_statement = connection.prepare(
            "SELECT source_key, observed_at_unix_ns, event_id, revision, block_id, record_ordinal
             FROM d10_time_index",
        )?;
        let time_rows = time_statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if time_rows.len() != total_records {
            return Err(D10Error::Corrupt(
                "time index row count differs from decoded records",
            ));
        }
        let mut seen_slots = BTreeSet::new();
        for row in time_rows {
            let (source_key, observed, event_id, revision, block_id, ordinal) = row;
            let revision = u32::try_from(revision)
                .map_err(|_| D10Error::Corrupt("time index revision range"))?;
            let ordinal =
                u8::try_from(ordinal).map_err(|_| D10Error::Corrupt("time index ordinal range"))?;
            let locator = decoded_slots
                .get(&(block_id, ordinal))
                .ok_or(D10Error::Corrupt(
                    "time index row references unknown decoded slot",
                ))?;
            if locator.source_key != source_key
                || locator.observed_at_unix_ns != observed as u64
                || locator.event_id != event_id
                || locator.revision != revision
            {
                return Err(D10Error::Corrupt(
                    "time index row differs from decoded locator",
                ));
            }
            if !seen_slots.insert((block_id, ordinal)) {
                return Err(D10Error::InvalidSlot);
            }
        }
    } else {
        let time_table_count: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = 'd10_time_index'",
            [],
            |row| row.get(0),
        )?;
        if time_table_count != 0 {
            return Err(D10Error::SchemaMismatch);
        }
    }
    Ok(ValidationSummary {
        blocks: block_ids.len(),
        records: total_records,
        replayed_records: 0,
    })
}

fn validate_arm(connection: &Connection, arm: Arm) -> Result<ValidationSummary, D10Error> {
    ensure_expected_schema(connection, arm)?;
    if connection
        .query_row("PRAGMA foreign_key_check", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .is_some()
    {
        return Err(D10Error::Corrupt("foreign key check failed"));
    }
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(D10Error::Corrupt("SQLite integrity check failed"));
    }
    if arm == Arm::Original {
        validate_original(connection)
    } else {
        validate_compact(connection, arm)
    }
}

fn sort_locators(locators: &mut [ObservationLocator]) {
    locators.sort_by(|left, right| {
        left.source_key
            .cmp(&right.source_key)
            .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
            .then_with(|| left.revision.cmp(&right.revision))
    });
}

fn reconstruct_arm_locators(
    connection: &Connection,
    arm: Arm,
) -> Result<Vec<ObservationLocator>, D10Error> {
    let mut locators = if arm == Arm::Original {
        load_original_locators(connection)?
    } else {
        let mut statement =
            connection.prepare("SELECT block_id FROM d10_compact_blocks ORDER BY block_id")?;
        let block_ids = statement
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut locators = Vec::new();
        for block_id in block_ids {
            let decoded = read_compact_block_persisted(connection, block_id)?;
            for entry in decoded.entries {
                locators.push(entry.locator);
            }
        }
        locators
    };
    sort_locators(&mut locators);
    Ok(locators)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BlockPage {
    pub(crate) blocks: Vec<DecodedCompactBlock>,
    pub(crate) next_cursor: Option<i64>,
}

pub(crate) fn bounded_block_iterator(
    connection: &Connection,
    grant: &GrantHandle,
    after_block_id: Option<i64>,
    limit: usize,
) -> Result<BlockPage, D10Error> {
    if limit == 0 || limit > MAX_BLOCK_ITERATOR_LIMIT {
        return Err(D10Error::InvalidLimit("block iterator limit must be 1..=8"));
    }
    if let Some(cursor) = after_block_id
        && cursor <= 0
    {
        return Err(D10Error::InvalidLimit(
            "block iterator cursor must be positive",
        ));
    }
    let auth = authenticate_grant(connection, grant)?;
    let mut statement = connection.prepare(
        "SELECT block_id FROM d10_compact_blocks
         WHERE source_key = ?1 AND source_id = ?2 AND session_id IS ?3
           AND access_domain = ?4 AND grant_binding = ?5 AND block_id > ?6
         ORDER BY block_id LIMIT ?7",
    )?;
    let ids = statement
        .query_map(
            params![
                auth.source_key,
                auth.owner.source_id(),
                auth.owner.session_id(),
                auth.owner.access_domain(),
                auth.grant_binding.as_slice(),
                after_block_id.unwrap_or(0),
                (limit + 1) as i64,
            ],
            |row| row.get::<_, i64>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = ids.len() > limit;
    let selected = ids.into_iter().take(limit).collect::<Vec<_>>();
    let next_cursor = if has_more {
        selected.last().copied()
    } else {
        None
    };
    let mut blocks = Vec::with_capacity(selected.len());
    for block_id in selected {
        blocks.push(read_compact_block_by_id_auth(connection, &auth, block_id)?);
    }
    Ok(BlockPage {
        blocks,
        next_cursor,
    })
}

fn exact_lookup_block_ids(
    connection: &Connection,
    auth: &AuthenticatedGrant,
) -> Result<Vec<i64>, D10Error> {
    let mut statement = connection.prepare(
        "SELECT block_id FROM d10_compact_blocks
         WHERE source_key = ?1 AND source_id = ?2 AND session_id IS ?3
           AND access_domain = ?4 AND grant_binding = ?5
         ORDER BY block_id LIMIT ?6",
    )?;
    let ids = statement
        .query_map(
            params![
                auth.source_key,
                auth.owner.source_id(),
                auth.owner.session_id(),
                auth.owner.access_domain(),
                auth.grant_binding.as_slice(),
                (MAX_EXACT_LOOKUP_SCAN_BLOCKS + 1) as i64,
            ],
            |row| row.get::<_, i64>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > MAX_EXACT_LOOKUP_SCAN_BLOCKS {
        return Err(D10Error::ScanLimitExceeded);
    }
    Ok(ids)
}

fn scan_blocks_for_auth(
    connection: &Connection,
    auth: &AuthenticatedGrant,
) -> Result<Vec<DecodedCompactBlock>, D10Error> {
    exact_lookup_block_ids(connection, auth)?
        .into_iter()
        .map(|block_id| read_compact_block_by_id_auth(connection, auth, block_id))
        .collect()
}

fn verify_exact_entry(
    decoded: &DecodedCompactBlock,
    ordinal: usize,
    requested_event_id: &str,
    requested_revision: u32,
    expected_event_digest: Option<[u8; 32]>,
    expected_record_digest: Option<[u8; 32]>,
) -> Result<ObservationLocator, D10Error> {
    let entry = decoded.entries.get(ordinal).ok_or(D10Error::Corrupt(
        "exact lookup ordinal is outside decoded block",
    ))?;
    if entry.locator.event_id != requested_event_id || entry.locator.revision != requested_revision
    {
        return Err(D10Error::Corrupt(
            "exact lookup block slot differs from key",
        ));
    }
    let LocatorState::Archive { record_digest, .. } = entry.locator.state else {
        return Err(D10Error::Corrupt("exact lookup entry is not archived"));
    };
    if expected_event_digest.is_some_and(|digest| digest != entry.locator.event_digest)
        || expected_record_digest.is_some_and(|digest| digest != record_digest)
    {
        return Err(D10Error::Corrupt(
            "exact lookup digest differs from decoded record",
        ));
    }
    Ok(entry.locator.clone())
}

fn inline_replay_ordinal(
    decoded: &DecodedCompactBlock,
    event_id: &str,
    revision: u32,
) -> Result<Option<usize>, D10Error> {
    let replay = decoded.inline_replay.as_ref().ok_or(D10Error::Corrupt(
        "decoded inline replay metadata is missing",
    ))?;
    Ok(replay
        .get(&(event_id.as_bytes().to_vec(), revision))
        .copied())
}

fn resolve_inline_replay_lookup<'a>(
    blocks: &'a [DecodedCompactBlock],
    event_id: &str,
    revision: u32,
) -> Result<Option<(&'a DecodedCompactBlock, usize)>, D10Error> {
    for decoded in blocks {
        if let Some(ordinal) = inline_replay_ordinal(decoded, event_id, revision)? {
            return Ok(Some((decoded, ordinal)));
        }
    }
    Ok(None)
}

pub(crate) fn exact_lookup(
    connection: &Connection,
    arm: Arm,
    grant: &GrantHandle,
    source_key: i64,
    event_id: &str,
    revision: u32,
) -> Result<ObservationLocator, D10Error> {
    validate_text_field("event_id", event_id, MAX_EVENT_ID_BYTES, true)?;
    let auth = authenticate_grant(connection, grant)?;
    if source_key != auth.source_key {
        return Err(D10Error::ScopeDenied);
    }
    match arm {
        Arm::Original => {
            let row = connection
                .query_row(
                    "SELECT source_key, session_id, event_id, revision, history_sequence,
                            event_digest, operation_id, observed_at_unix_ns, worker_id,
                            turn_id, state, block_id, record_ordinal, record_digest
                     FROM d10_orig_locators
                     WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                    params![source_key, event_id, i64::from(revision)],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, Vec<u8>>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, i64>(7)?,
                            row.get::<_, Option<String>>(8)?,
                            row.get::<_, Option<String>>(9)?,
                            row.get::<_, String>(10)?,
                            row.get::<_, Option<i64>>(11)?,
                            row.get::<_, Option<i64>>(12)?,
                            row.get::<_, Option<Vec<u8>>>(13)?,
                        ))
                    },
                )
                .optional()?
                .ok_or(D10Error::KeyNotFound)?;
            if row.1 != auth.owner.session_id().map(str::to_owned) {
                return Err(D10Error::ScopeDenied);
            }
            let event_digest: [u8; 32] = row
                .5
                .try_into()
                .map_err(|_| D10Error::Corrupt("original event digest length"))?;
            let state = match row.10.as_str() {
                "archive" => {
                    let record_digest: [u8; 32] = row
                        .13
                        .ok_or(D10Error::Corrupt("original archive digest missing"))?
                        .try_into()
                        .map_err(|_| D10Error::Corrupt("original record digest length"))?;
                    LocatorState::Archive {
                        block_id: row.11.ok_or(D10Error::Corrupt("original block missing"))?,
                        record_ordinal: u8::try_from(
                            row.12
                                .ok_or(D10Error::Corrupt("original ordinal missing"))?,
                        )
                        .map_err(|_| D10Error::Corrupt("original ordinal range"))?,
                        record_digest,
                    }
                }
                "hot" => LocatorState::Hot,
                "retired" => LocatorState::Retired,
                _ => return Err(D10Error::Corrupt("original locator state")),
            };
            let locator = ObservationLocator {
                source_key: row.0,
                session_id: row.1,
                event_id: row.2,
                revision: u32::try_from(row.3)
                    .map_err(|_| D10Error::Corrupt("original revision range"))?,
                history_sequence: u64::try_from(row.4)
                    .map_err(|_| D10Error::Corrupt("original history sequence range"))?,
                event_digest,
                operation_id: row.6,
                observed_at_unix_ns: u64::try_from(row.7)
                    .map_err(|_| D10Error::Corrupt("original observed time range"))?,
                worker_id: row.8,
                turn_id: row.9,
                state,
            };
            validate_locator(&locator)?;
            if let LocatorState::Archive {
                block_id,
                record_ordinal,
                record_digest,
            } = locator.state
            {
                let decoded = read_original_block_by_id_auth(connection, &auth, block_id)?;
                let record = decoded
                    .records
                    .get(usize::from(record_ordinal))
                    .ok_or(D10Error::Corrupt("original exact slot missing"))?;
                verify_envelope_matches_locator(record, &locator, record_digest)?;
            }
            Ok(locator)
        }
        Arm::LookupOnly => {
            let found = connection
                .query_row(
                    "SELECT event_digest, record_digest, state, block_id, record_ordinal
                     FROM d10_lookup_replay
                     WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                    params![source_key, event_id, i64::from(revision)],
                    |row| {
                        Ok((
                            row.get::<_, Vec<u8>>(0)?,
                            row.get::<_, Option<Vec<u8>>>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                            row.get::<_, Option<i64>>(4)?,
                        ))
                    },
                )
                .optional()?
                .ok_or(D10Error::KeyNotFound)?;
            if found.2 != "archive" {
                return Err(D10Error::NotArchived);
            }
            let event_digest: [u8; 32] = found
                .0
                .try_into()
                .map_err(|_| D10Error::Corrupt("lookup event digest length"))?;
            let record_digest: [u8; 32] = found
                .1
                .ok_or(D10Error::Corrupt("lookup record digest missing"))?
                .try_into()
                .map_err(|_| D10Error::Corrupt("lookup record digest length"))?;
            let block_id = found.3.ok_or(D10Error::Corrupt("lookup block missing"))?;
            let ordinal =
                usize::try_from(found.4.ok_or(D10Error::Corrupt("lookup ordinal missing"))?)
                    .map_err(|_| D10Error::Corrupt("lookup ordinal range"))?;
            let decoded = read_compact_block_by_id_auth(connection, &auth, block_id)?;
            let locator = verify_exact_entry(
                &decoded,
                ordinal,
                event_id,
                revision,
                Some(event_digest),
                Some(record_digest),
            )?;
            ensure_batch_exists(connection, locator.source_key, locator.history_sequence)?;
            Ok(locator)
        }
        Arm::InlineReplay => {
            let blocks = scan_blocks_for_auth(connection, &auth)?;
            if let Some((decoded, ordinal)) =
                resolve_inline_replay_lookup(&blocks, event_id, revision)?
            {
                let locator = verify_exact_entry(decoded, ordinal, event_id, revision, None, None)?;
                ensure_batch_exists(connection, locator.source_key, locator.history_sequence)?;
                return Ok(locator);
            }
            Err(D10Error::KeyNotFound)
        }
        Arm::ExternalInlineReplay => {
            if !locator_map_index_present(connection)? {
                return Err(D10Error::Corrupt("external locator map table is missing"));
            }
            let mut found = None;
            // Decode at most one block at a time. A hit does not terminate the
            // scan: later authorized blocks can contain duplicates or corruption.
            for block_id in exact_lookup_block_ids(connection, &auth)? {
                let decoded = read_compact_block_by_id_auth(connection, &auth, block_id)?;
                for (ordinal, entry) in decoded.entries.iter().enumerate() {
                    if entry.locator.event_id != event_id || entry.locator.revision != revision {
                        continue;
                    }
                    if found.is_some() {
                        return Err(D10Error::Corrupt("duplicate external exact key"));
                    }
                    let locator =
                        verify_exact_entry(&decoded, ordinal, event_id, revision, None, None)?;
                    let locator_keys = load_candidate_locator_map(
                        connection,
                        decoded.block_id,
                        decoded.source_key,
                        decoded.record_count as i64,
                        i64::try_from(decoded.first_observed_at_unix_ns).map_err(|_| {
                            D10Error::Corrupt("external locator first time overflow")
                        })?,
                        i64::try_from(decoded.last_observed_at_unix_ns).map_err(|_| {
                            D10Error::Corrupt("external locator last time overflow")
                        })?,
                    )?;
                    let map_entry = locator_keys
                        .iter()
                        .find(|entry| usize::from(entry.record_ordinal) == ordinal)
                        .ok_or(D10Error::Corrupt("external locator map slot missing"))?;
                    let LocatorState::Archive { record_digest, .. } = locator.state else {
                        return Err(D10Error::Corrupt("external exact lookup is not archived"));
                    };
                    if map_entry.source_key != locator.source_key
                        || map_entry.event_id != locator.event_id
                        || map_entry.revision != locator.revision
                        || map_entry.event_digest != locator.event_digest
                        || map_entry.record_digest != record_digest
                    {
                        return Err(D10Error::Corrupt(
                            "external locator map entry differs from block",
                        ));
                    }
                    found = Some(locator);
                }
            }
            let locator = found.ok_or(D10Error::KeyNotFound)?;
            ensure_batch_exists(connection, locator.source_key, locator.history_sequence)?;
            Ok(locator)
        }
        Arm::InlineReplayTimeIndex => {
            let mut statement = connection.prepare(
                "SELECT observed_at_unix_ns, block_id, record_ordinal
                 FROM d10_time_index
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
                 ORDER BY observed_at_unix_ns, block_id, record_ordinal",
            )?;
            let rows = statement
                .query_map(params![source_key, event_id, i64::from(revision)], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let [(observed, block_id, ordinal)] = rows.as_slice() else {
                return if rows.is_empty() {
                    Err(D10Error::KeyNotFound)
                } else {
                    Err(D10Error::Corrupt(
                        "time index lookup is not unique for an exact key",
                    ))
                };
            };
            let observed = u64::try_from(*observed)
                .map_err(|_| D10Error::Corrupt("time index observed time range"))?;
            let ordinal = usize::try_from(*ordinal)
                .map_err(|_| D10Error::Corrupt("time index ordinal range"))?;
            let decoded = read_compact_block_by_id_auth(connection, &auth, *block_id)?;
            let locator = verify_exact_entry(&decoded, ordinal, event_id, revision, None, None)?;
            if locator.observed_at_unix_ns != observed {
                return Err(D10Error::Corrupt(
                    "time index row differs from decoded locator",
                ));
            }
            ensure_batch_exists(connection, locator.source_key, locator.history_sequence)?;
            Ok(locator)
        }
    }
}

// ---------------------------------------------------------------------------
// Diagnostic storage accounting for the prototype. These numbers are
// diagnostic only and are explicitly not an archive gate result.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObjectBytes {
    pub(crate) object_type: String,
    pub(crate) name: String,
    pub(crate) table_name: String,
    pub(crate) bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArmMeasurement {
    pub(crate) arm: Arm,
    pub(crate) label: String,
    pub(crate) page_size: u64,
    pub(crate) page_count: u64,
    pub(crate) freelist_pages: u64,
    pub(crate) allocated_bytes: u64,
    pub(crate) file_bytes: u64,
    pub(crate) record_count: u64,
    pub(crate) block_count: u64,
    pub(crate) block_frame_bytes: u64,
    pub(crate) block_header_bytes: u64,
    pub(crate) block_compressed_payload_bytes: u64,
    pub(crate) block_uncompressed_payload_bytes: u64,
    pub(crate) metadata_header_prefix_bytes: u64,
    pub(crate) dictionary_bytes: u64,
    pub(crate) time_dictionary_bytes: u64,
    pub(crate) record_entry_bytes: u64,
    pub(crate) inline_replay_bytes: u64,
    pub(crate) metadata_uncompressed_bytes: u64,
    pub(crate) records_section_uncompressed_bytes: u64,
    pub(crate) supporting_index_bytes: u64,
    pub(crate) constraint_index_bytes: u64,
    pub(crate) explicit_index_bytes: u64,
    pub(crate) component_bytes: BTreeMap<String, u64>,
    pub(crate) objects: Vec<ObjectBytes>,
}

fn classify_object_name(name: &str) -> &'static str {
    if name.starts_with("agenturm_v3_replay_") {
        "replay"
    } else if name.starts_with("d10_orig_blocks") || name.starts_with("d10_compact_blocks") {
        "blocks"
    } else if name.starts_with("d10_orig_locators") || name.starts_with("d14_locator_maps") {
        "locators"
    } else if name.starts_with("d10_lookup_replay") {
        "lookup_replay"
    } else if name.starts_with("d10_time_index") {
        "time_index"
    } else if name.starts_with("d10_grants") {
        "grants"
    } else if name.starts_with("d10_sources") || name.starts_with("d10_batches") {
        "batch_catalog"
    } else {
        "other"
    }
}

pub(crate) fn measure_arm(store: &PrototypeStore, label: &str) -> Result<ArmMeasurement, D10Error> {
    let vacuum_path = store
        .db_path
        .parent()
        .ok_or(D10Error::InvalidInput("database has no parent directory"))?
        .join(format!("{label}-vacuum-into.sqlite"));
    if vacuum_path.exists() {
        fs::remove_file(&vacuum_path)
            .map_err(|_| D10Error::InvalidInput("failed to remove stale vacuum copy"))?;
    }
    store.connection.execute(
        "VACUUM INTO ?1",
        params![vacuum_path.to_string_lossy().as_ref()],
    )?;
    let vacuum = Connection::open_with_flags(
        &vacuum_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let page_size: u64 = vacuum.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let page_count: u64 = vacuum.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let freelist_pages: u64 = vacuum.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let file_bytes = fs::metadata(&vacuum_path)
        .map_err(|_| D10Error::InvalidInput("failed to stat vacuum copy"))?
        .len();

    let mut dbstat_bytes = BTreeMap::new();
    {
        let mut statement = vacuum.prepare("SELECT name, SUM(pgsize) FROM dbstat GROUP BY name")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (name, bytes) = row?;
            dbstat_bytes.insert(name, u64::try_from(bytes).unwrap_or(0));
        }
    }
    let mut objects = Vec::new();
    let mut component_bytes: BTreeMap<String, u64> = BTreeMap::new();
    let mut supporting_index_bytes = 0u64;
    let mut constraint_index_bytes = 0u64;
    let mut explicit_index_bytes = 0u64;
    let mut listed_bytes = 0u64;
    {
        let mut statement = vacuum.prepare(
            "SELECT type, name, tbl_name FROM sqlite_schema
             WHERE name IS NOT NULL ORDER BY type, name",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (object_type, name, table_name) = row?;
            let bytes = dbstat_bytes.get(&name).copied().unwrap_or(0);
            listed_bytes += bytes;
            if object_type == "index" || name.starts_with("sqlite_autoindex_") {
                supporting_index_bytes += bytes;
                if name.starts_with("sqlite_autoindex_") {
                    constraint_index_bytes += bytes;
                } else {
                    explicit_index_bytes += bytes;
                }
            }
            // Attribute indexes and autoindexes to their owning table so
            // constraint storage is included in the component breakdown.
            let component_source = if object_type == "index" {
                table_name.as_str()
            } else {
                name.as_str()
            };
            let component = classify_object_name(component_source);
            *component_bytes.entry(component.to_owned()).or_insert(0) += bytes;
            objects.push(ObjectBytes {
                object_type,
                name,
                table_name,
                bytes,
            });
        }
        let catalog_bytes = dbstat_bytes
            .values()
            .sum::<u64>()
            .saturating_sub(listed_bytes);
        if catalog_bytes > 0 {
            *component_bytes
                .entry("sqlite_catalog".to_owned())
                .or_insert(0) += catalog_bytes;
        }
    }

    let mut metadata_header_prefix_bytes = 0u64;
    let mut dictionary_bytes = 0u64;
    let mut time_dictionary_bytes = 0u64;
    let mut record_entry_bytes = 0u64;
    let mut inline_replay_bytes = 0u64;
    let mut metadata_uncompressed_bytes = 0u64;
    let mut records_section_uncompressed_bytes = 0u64;

    let (record_count, block_count, block_frame_bytes, block_header_bytes) = if store.arm
        == Arm::Original
    {
        let (records, blocks, frames): (i64, i64, i64) = store.connection.query_row(
            "SELECT COALESCE(SUM(record_count), 0),
                        COUNT(*),
                        COALESCE(SUM(length(frame)), 0)
                 FROM d10_orig_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        (
            u64::try_from(records).unwrap_or(0),
            u64::try_from(blocks).unwrap_or(0),
            u64::try_from(frames).unwrap_or(0),
            u64::try_from(blocks).unwrap_or(0) * evidence_codec::HEADER_BYTES as u64,
        )
    } else {
        let (records, blocks, frames, headers): (i64, i64, i64, i64) = store.connection.query_row(
            "SELECT COALESCE(SUM(record_count), 0),
                            COUNT(*),
                            COALESCE(SUM(length(frame)), 0),
                            COALESCE(SUM(header_len), 0)
                     FROM d10_compact_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let mut block_ids = Vec::new();
        {
            let mut statement = store
                .connection
                .prepare("SELECT block_id FROM d10_compact_blocks")?;
            let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
            for row in rows {
                block_ids.push(row?);
            }
        }
        for block_id in block_ids {
            let decoded = read_compact_block_persisted(&store.connection, block_id)?;
            metadata_header_prefix_bytes += decoded.layout.header_prefix as u64;
            dictionary_bytes += decoded.layout.dictionaries as u64;
            time_dictionary_bytes += decoded.layout.times as u64;
            record_entry_bytes += decoded.layout.entries as u64;
            inline_replay_bytes += decoded.layout.inline_replay as u64;
            metadata_uncompressed_bytes += decoded.metadata_len as u64;
            records_section_uncompressed_bytes += decoded.records_len as u64;
        }
        (
            u64::try_from(records).unwrap_or(0),
            u64::try_from(blocks).unwrap_or(0),
            u64::try_from(frames).unwrap_or(0),
            u64::try_from(headers).unwrap_or(0),
        )
    };

    let (compressed_payload, uncompressed_payload): (i64, i64) = if store.arm == Arm::Original {
        store.connection.query_row(
            "SELECT COALESCE(SUM(compressed_len), 0), COALESCE(SUM(uncompressed_len), 0)
             FROM d10_orig_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
    } else {
        store.connection.query_row(
            "SELECT COALESCE(SUM(compressed_len), 0), COALESCE(SUM(uncompressed_len), 0)
             FROM d10_compact_blocks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
    };
    let block_compressed_payload_bytes = u64::try_from(compressed_payload).unwrap_or(0);
    let block_uncompressed_payload_bytes = u64::try_from(uncompressed_payload).unwrap_or(0);
    debug_assert_eq!(
        metadata_uncompressed_bytes + records_section_uncompressed_bytes,
        if store.arm == Arm::Original {
            0
        } else {
            block_uncompressed_payload_bytes
        }
    );

    let allocated_bytes = page_size.saturating_mul(page_count);
    Ok(ArmMeasurement {
        arm: store.arm,
        label: label.to_owned(),
        page_size,
        page_count,
        freelist_pages,
        allocated_bytes,
        file_bytes,
        record_count,
        block_count,
        block_frame_bytes,
        block_header_bytes,
        block_compressed_payload_bytes,
        block_uncompressed_payload_bytes,
        metadata_header_prefix_bytes,
        dictionary_bytes,
        time_dictionary_bytes,
        record_entry_bytes,
        inline_replay_bytes,
        metadata_uncompressed_bytes,
        records_section_uncompressed_bytes,
        supporting_index_bytes,
        constraint_index_bytes,
        explicit_index_bytes,
        component_bytes,
        objects,
    })
}

impl ArmMeasurement {
    pub(crate) fn allocated_per_event(&self) -> f64 {
        self.allocated_bytes as f64 / self.record_count.max(1) as f64
    }
    pub(crate) fn file_per_event(&self) -> f64 {
        self.file_bytes as f64 / self.record_count.max(1) as f64
    }
    pub(crate) fn compressed_payload_per_event(&self) -> f64 {
        self.block_compressed_payload_bytes as f64 / self.record_count.max(1) as f64
    }
    pub(crate) fn frame_per_event(&self) -> f64 {
        self.block_frame_bytes as f64 / self.record_count.max(1) as f64
    }
    pub(crate) fn print_diagnostic(&self) {
        println!(
            "[D10 PROTOTYPE DIAGNOSTIC - NOT AN ARCHIVE GATE PASS] arm={} label={}",
            self.arm.as_str(),
            self.label
        );
        println!(
            "  events={} blocks={} sqlite_allocated={} ({:.3} B/event) vacuum_file={} ({:.3} B/event) page_size={} pages={} freelist_pages={}",
            self.record_count,
            self.block_count,
            self.allocated_bytes,
            self.allocated_per_event(),
            self.file_bytes,
            self.file_per_event(),
            self.page_size,
            self.page_count,
            self.freelist_pages
        );
        println!(
            "  frames: blob_bytes={} ({:.3} B/event) header_bytes={} compressed_payload={} ({:.3} B/event) declared_uncompressed={} frame_total ({:.3} B/event)",
            self.block_frame_bytes,
            self.frame_per_event(),
            self.block_header_bytes,
            self.block_compressed_payload_bytes,
            self.compressed_payload_per_event(),
            self.block_uncompressed_payload_bytes,
            self.block_frame_bytes as f64 / self.record_count.max(1) as f64
        );
        println!(
            "  compact_metadata: header_prefix={} dictionaries={} time_dictionary={} record_entries={} inline_replay={} metadata_uncompressed={} records_section_uncompressed={} combined_uncompressed={}",
            self.metadata_header_prefix_bytes,
            self.dictionary_bytes,
            self.time_dictionary_bytes,
            self.record_entry_bytes,
            self.inline_replay_bytes,
            self.metadata_uncompressed_bytes,
            self.records_section_uncompressed_bytes,
            self.metadata_uncompressed_bytes + self.records_section_uncompressed_bytes
        );
        println!(
            "  supporting_index_bytes={} constraint_autoindex_bytes={} explicit_index_bytes={} components={:?}",
            self.supporting_index_bytes,
            self.constraint_index_bytes,
            self.explicit_index_bytes,
            self.component_bytes
        );
        for object in &self.objects {
            println!(
                "  object {:<5} {:<46} table={:<30} bytes={}",
                object.object_type, object.name, object.table_name, object.bytes
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Prototype-only handoff helpers: bounded blocking with hot accounting.
// ---------------------------------------------------------------------------

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct HotOversizedRecord {
    pub(crate) source_key: i64,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) event_digest: [u8; 32],
    pub(crate) envelope_bytes: Vec<u8>,
}

impl fmt::Debug for HotOversizedRecord {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotOversizedRecord")
            .field("source_key", &self.source_key)
            .field("event_id", &self.event_id)
            .field("revision", &self.revision)
            .field("event_digest", &self.event_digest)
            .field("envelope_bytes_len", &self.envelope_bytes.len())
            .field("envelope_bytes", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BoundedEncodeOutcome {
    Encoded(Box<EncodedCompactBlock>),
    StayedHot {
        records: Vec<HotOversizedRecord>,
        combined_bytes: usize,
        limit: usize,
        hot_records: usize,
        hot_bytes: usize,
    },
}

/// Route one candidate block: candidates with more than 128 records fail with
/// `TooManyRecords` because a block has only slots `0..=127`. An admitted
/// 128-record candidate is encoded when it obeys the combined
/// metadata+record 256 KiB cap; otherwise every candidate record stays hot and
/// the outcome reports the exact combined size/limit plus the retained hot
/// record count and envelope bytes. A record is never truncated to make it
/// fit. Hot records are caller-owned until admitted with `write_hot_records`
/// on the lookup-only arm (no persisted hot lookup row exists for other arms).
pub(crate) fn encode_or_keep_hot(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    inline_replay: bool,
) -> Result<BoundedEncodeOutcome, D10Error> {
    encode_or_keep_hot_with_flag(
        auth,
        block_id,
        entries,
        if inline_replay { FLAG_INLINE_REPLAY } else { 0 },
    )
}

pub(crate) fn encode_or_keep_hot_external(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
) -> Result<BoundedEncodeOutcome, D10Error> {
    encode_or_keep_hot_with_flag(auth, block_id, entries, FLAG_EXTERNAL_INLINE_REPLAY)
}

fn encode_or_keep_hot_with_flag(
    auth: &AuthenticatedGrant,
    block_id: i64,
    entries: &[CompactEntry],
    frame_flag: u8,
) -> Result<BoundedEncodeOutcome, D10Error> {
    if entries.is_empty() {
        return Err(D10Error::InvalidInput("block candidate is empty"));
    }
    if entries.len() > COMPACT_MAX_RECORDS {
        return Err(D10Error::TooManyRecords {
            count: entries.len(),
            limit: COMPACT_MAX_RECORDS,
        });
    }
    match encode_compact_block_with_flag(auth, block_id, entries, frame_flag) {
        Ok(encoded) => Ok(BoundedEncodeOutcome::Encoded(Box::new(encoded))),
        Err(D10Error::BlockTooLarge { bytes, limit }) => {
            let records = entries
                .iter()
                .map(|entry| {
                    if !matches!(entry.locator.state, LocatorState::Archive { .. }) {
                        return Err(D10Error::InvalidInput(
                            "hot routing requires archive candidate locator",
                        ));
                    }
                    Ok(HotOversizedRecord {
                        source_key: entry.locator.source_key,
                        event_id: entry.locator.event_id.clone(),
                        revision: entry.locator.revision,
                        event_digest: entry.locator.event_digest,
                        envelope_bytes: entry.envelope_bytes.clone(),
                    })
                })
                .collect::<Result<Vec<_>, D10Error>>()?;
            let hot_records = records.len();
            let hot_bytes = records
                .iter()
                .map(|record| record.envelope_bytes.len())
                .sum();
            Ok(BoundedEncodeOutcome::StayedHot {
                records,
                combined_bytes: bytes,
                limit,
                hot_records,
                hot_bytes,
            })
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_envelope;

    const TEST_SESSION: &str = "session-0000";

    fn sample_record(
        source_index: usize,
        number: usize,
        session: &str,
        revision: u32,
    ) -> FixtureRecord {
        let sequence = if source_index == 0 { 1 } else { 41 };
        let mut record = make_fixture_record(
            source_index,
            (source_index + 1) as i64,
            sequence,
            number,
            Some(session),
        )
        .expect("sample fixture record");
        if revision != 0 {
            record.observation.revision = revision;
            record.payload = serde_json::to_vec(&record.observation).expect("sample payload");
            record.event_digest = sha256(&record.payload);
        }
        record
    }

    fn entry_for(record: &FixtureRecord, block_id: i64, ordinal: u8) -> CompactEntry {
        let envelope = record_envelope(record)
            .encode()
            .expect("sample envelope encodes");
        let record_digest = sha256(&envelope);
        CompactEntry {
            locator: record_archived_locator(record, block_id, ordinal, record_digest),
            envelope_bytes: envelope,
        }
    }

    fn grant_handle(
        connection: &Connection,
        source_index: usize,
        session_id: Option<&str>,
    ) -> GrantHandle {
        fixture_grant_handle(
            connection,
            SOURCES[source_index],
            session_id.map(str::to_owned),
        )
        .expect("fixture grant handle")
    }

    fn session_auth(
        connection: &Connection,
        source_index: usize,
        session_id: &str,
    ) -> (GrantHandle, AuthenticatedGrant) {
        let handle = grant_handle(connection, source_index, None);
        let base = authenticate_grant(connection, &handle).expect("base auth");
        let auth = base
            .with_session(Some(session_id.to_owned()))
            .expect("session auth");
        (handle, auth)
    }

    fn source_plan_grants(connection: &Connection) -> BTreeMap<String, AuthenticatedGrant> {
        let mut grants = BTreeMap::new();
        for (index, source_id) in SOURCES.iter().enumerate() {
            let handle = grant_handle(connection, index, None);
            grants.insert(
                (*source_id).to_owned(),
                authenticate_grant(connection, &handle).expect("source grant auth"),
            );
        }
        grants
    }

    fn locator_index(
        locators: &[ObservationLocator],
    ) -> BTreeMap<(i64, Vec<u8>, u32), ObservationLocator> {
        locators
            .iter()
            .map(|locator| {
                (
                    (
                        locator.source_key,
                        locator.event_id.as_bytes().to_vec(),
                        locator.revision,
                    ),
                    locator.clone(),
                )
            })
            .collect()
    }

    fn hot_record_for(record: &FixtureRecord) -> HotOversizedRecord {
        let envelope = record_envelope(record)
            .encode()
            .expect("hot fixture envelope encodes");
        HotOversizedRecord {
            source_key: record.source_key,
            event_id: record.observation.event_id.clone(),
            revision: record.observation.revision,
            event_digest: record.event_digest,
            envelope_bytes: envelope,
        }
    }

    fn oversized_fixture_record(number: usize) -> FixtureRecord {
        let mut oversized = sample_record(0, number, TEST_SESSION, 0);
        oversized.payload.clear();
        oversized.event_digest = sha256(&[]);
        let envelope_overhead = record_envelope(&oversized)
            .encode()
            .expect("empty payload envelope")
            .len();
        let max_payload_len = evidence_envelope::MAX_ENVELOPE_BYTES - envelope_overhead;
        oversized.payload = vec![b'x'; max_payload_len];
        oversized.event_digest = sha256(&oversized.payload);
        oversized
    }

    fn recompute_header_digest(frame: &mut [u8], header_len: usize) {
        let mut hasher = Sha256::new();
        hasher.update(b"agenturm-v2-d10-block-header/1\0");
        hasher.update(&frame[..56]);
        hasher.update(&frame[COMPACT_FIXED_HEADER_BYTES..header_len]);
        let digest: [u8; 32] = hasher.finalize().into();
        frame[56..88].copy_from_slice(&digest);
    }

    fn decode_frame_payload(auth: &AuthenticatedGrant, block_id: i64, frame: &[u8]) -> Vec<u8> {
        let header = parse_fixed_and_variable_header(auth, block_id, frame)
            .expect("valid fixture frame header");
        zstd_decompress_bounded(header.compressed, header.uncompressed_len)
            .expect("valid fixture compressed payload")
    }

    fn rebuild_frame_payload(
        auth: &AuthenticatedGrant,
        block_id: i64,
        frame: &[u8],
        payload: &[u8],
        uncompressed_override: Option<usize>,
    ) -> Vec<u8> {
        let header = parse_fixed_and_variable_header(auth, block_id, frame)
            .expect("valid fixture frame header");
        let compressed = zstd_compress_bounded(payload).expect("compress tampered payload");
        let mut rebuilt = frame[..header.header_len].to_vec();
        rebuilt[20..24].copy_from_slice(
            &u32::try_from(compressed.len())
                .expect("compressed length fits u32")
                .to_le_bytes(),
        );
        if let Some(uncompressed_len) = uncompressed_override {
            rebuilt[16..20].copy_from_slice(
                &u32::try_from(uncompressed_len)
                    .expect("uncompressed length fits u32")
                    .to_le_bytes(),
            );
        }
        rebuilt[24..56].copy_from_slice(&sha256(payload));
        recompute_header_digest(&mut rebuilt, header.header_len);
        rebuilt.extend_from_slice(&compressed);
        rebuilt
    }

    #[test]
    fn v2_d10_roundtrip() {
        let root = TempRoot::new("roundtrip").expect("temp root");
        let records = fixture_records().expect("fixture records");
        assert_eq!(records.len(), 20_000);
        assert_eq!(
            canonical_a01_digest(&records).expect("canonical digest"),
            TOOL_HEAVY_A01_SHA256
        );

        let arms = [
            Arm::Original,
            Arm::LookupOnly,
            Arm::InlineReplay,
            Arm::InlineReplayTimeIndex,
        ];
        let mut baseline: Option<Vec<ObservationLocator>> = None;
        let mut measurements = Vec::new();
        let mut baseline_map: BTreeMap<(i64, Vec<u8>, u32), ObservationLocator> = BTreeMap::new();

        for arm in arms {
            let store = build_full_store(&root, arm.as_str(), arm, &records)
                .expect("build full prototype store");
            let summary = validate_arm(&store.connection, arm).expect("validate prototype arm");
            assert_eq!(summary.records, 20_000, "arm {}", arm.as_str());
            assert_eq!(summary.blocks, 200, "arm {}", arm.as_str());
            let reconstructed =
                reconstruct_arm_locators(&store.connection, arm).expect("reconstruct locators");
            assert_eq!(reconstructed.len(), 20_000, "arm {}", arm.as_str());
            if let Some(expected) = baseline.as_ref() {
                assert_eq!(
                    &reconstructed,
                    expected,
                    "all original locator fields differ for arm {}",
                    arm.as_str()
                );
            } else {
                baseline_map = locator_index(&reconstructed);
                baseline = Some(reconstructed.clone());
            }
            for record in &records {
                let expected_envelope = record_envelope(record)
                    .encode()
                    .expect("expected envelope encodes");
                let expected_digest = sha256(&expected_envelope);
                let expected_locator = baseline_map
                    .get(&(
                        record.source_key,
                        record.observation.event_id.as_bytes().to_vec(),
                        record.observation.revision,
                    ))
                    .expect("baseline for record digest comparison");
                assert!(
                    matches!(
                        expected_locator.state,
                        LocatorState::Archive { record_digest, .. }
                            if record_digest == expected_digest
                    ),
                    "exact envelope digest preserved for {}",
                    record.observation.event_id
                );
            }
            for locator in &reconstructed {
                let number: usize = locator
                    .event_id
                    .strip_prefix("fixture-event-")
                    .expect("fixture event prefix")
                    .parse()
                    .expect("fixture event number");
                let first_batch = if locator.source_key == 1 { 1 } else { 41 };
                assert_eq!(
                    locator.history_sequence,
                    first_batch + (number / ADMISSION_BATCH_RECORDS) as u64,
                    "batch sequence preserved"
                );
            }

            // Exercise the exact-lookup and bounded-iterator handoff APIs on
            // representative archived records for every arm. Reconstruction
            // above already compared every one of the 20,000 records.
            let samples: Vec<&FixtureRecord> = records
                .iter()
                .enumerate()
                .filter(|(index, _)| *index % 1_000 == 0 || *index == 9_999 || *index == 19_999)
                .map(|(_, record)| record)
                .collect();
            for record in samples {
                let session = record
                    .observation
                    .identity
                    .session_id
                    .as_deref()
                    .expect("fixture session");
                let handle = grant_handle(&store.connection, record.source_index, Some(session));
                let found = exact_lookup(
                    &store.connection,
                    arm,
                    &handle,
                    record.source_key,
                    &record.observation.event_id,
                    record.observation.revision,
                )
                .expect("exact lookup finds archived record");
                let expected = baseline_map
                    .get(&(
                        record.source_key,
                        record.observation.event_id.as_bytes().to_vec(),
                        record.observation.revision,
                    ))
                    .expect("baseline locator");
                assert_eq!(&found, expected);
                assert!(matches!(found.state, LocatorState::Archive { .. }));
            }
            if arm.is_compact() {
                let sample = &records[0];
                let session = sample
                    .observation
                    .identity
                    .session_id
                    .as_deref()
                    .expect("fixture session");
                let handle = grant_handle(&store.connection, 0, Some(session));
                let page = bounded_block_iterator(&store.connection, &handle, None, 4)
                    .expect("bounded iterator");
                assert_eq!(page.blocks.len(), 1);
                assert_eq!(page.next_cursor, None);
                assert_eq!(page.blocks[0].entries.len(), 100);
                assert!(
                    page.blocks
                        .iter()
                        .all(|block| block.entries.len() <= COMPACT_MAX_RECORDS)
                );
            }

            let measurement = measure_arm(&store, arm.as_str()).expect("measure prototype arm");
            assert_eq!(measurement.record_count, 20_000);
            assert_eq!(measurement.block_count, 200);
            assert!(measurement.allocated_bytes > 0);
            assert!(measurement.block_frame_bytes > 0);
            assert_eq!(
                measurement.metadata_uncompressed_bytes
                    + measurement.records_section_uncompressed_bytes,
                if arm == Arm::Original {
                    0
                } else {
                    measurement.block_uncompressed_payload_bytes
                }
            );
            measurement.print_diagnostic();
            measurements.push(measurement);
        }

        println!("D10 prototype diagnostic summary (NOT AN ARCHIVE GATE PASS):");
        println!(
            "  columns: arm | sqlite_allocated B/event | vacuum_file B/event | frame_blob B/event | compressed_payload B/event | metadata_uncompressed | inline_replay_meta | indexes B | components"
        );
        for measurement in &measurements {
            println!(
                "  {} | {:.3} | {:.3} | {:.3} | {:.3} | {} | {} | {} | {:?}",
                measurement.arm.as_str(),
                measurement.allocated_per_event(),
                measurement.file_per_event(),
                measurement.frame_per_event(),
                measurement.compressed_payload_per_event(),
                measurement.metadata_uncompressed_bytes,
                measurement.inline_replay_bytes,
                measurement.supporting_index_bytes,
                measurement.component_bytes,
            );
        }
    }

    #[test]
    fn v2_d10_unique() {
        let root = TempRoot::new("unique").expect("temp root");
        let records = vec![
            sample_record(0, 0, TEST_SESSION, 0),
            sample_record(0, 1, TEST_SESSION, 0),
        ];

        let original = build_full_store(&root, "unique-original", Arm::Original, &records)
            .expect("build original");
        assert_eq!(
            validate_arm(&original.connection, Arm::Original)
                .expect("validate original")
                .records,
            2
        );
        let duplicate_slot = original
            .connection
            .execute(
                "INSERT INTO d10_orig_locators
                 (source_key, session_id, event_id, revision, history_sequence,
                  event_digest, operation_id, observed_at_unix_ns, worker_id, turn_id,
                  state, block_id, record_ordinal, record_digest)
                 SELECT source_key, session_id, 'duplicate-slot', revision, history_sequence,
                        zeroblob(32), operation_id, observed_at_unix_ns, worker_id, turn_id,
                        state, block_id, record_ordinal, record_digest
                 FROM d10_orig_locators LIMIT 1",
                [],
            )
            .expect_err("duplicate original block slot must fail");
        assert!(matches!(
            duplicate_slot,
            rusqlite::Error::SqliteFailure(_, _)
        ));

        let foreign_batch = original
            .connection
            .execute(
                "INSERT INTO d10_orig_locators
                 (source_key, session_id, event_id, revision, history_sequence,
                  event_digest, operation_id, observed_at_unix_ns, worker_id, turn_id,
                  state, block_id, record_ordinal, record_digest)
                 SELECT source_key, session_id, 'foreign-batch', revision, 999,
                        zeroblob(32), operation_id, observed_at_unix_ns, worker_id, turn_id,
                        state, block_id, record_ordinal, record_digest
                 FROM d10_orig_locators LIMIT 1",
                [],
            )
            .expect_err("missing batch referential integrity must fail");
        assert!(matches!(
            foreign_batch,
            rusqlite::Error::SqliteFailure(_, _)
        ));
        assert_eq!(
            validate_arm(&original.connection, Arm::Original)
                .expect("validate original after rejected writes")
                .records,
            2
        );

        let mut store =
            setup_store(&root, "unique-lookup", Arm::LookupOnly).expect("setup lookup store");
        let handle = grant_handle(&store.connection, 0, None);
        let base = authenticate_grant(&store.connection, &handle).expect("base auth");
        let auth = base
            .with_session(Some(TEST_SESSION.to_owned()))
            .expect("session auth");
        let block1 = encode_compact_block(
            &auth,
            1,
            &[entry_for(&records[0], 1, 0), entry_for(&records[1], 1, 1)],
            false,
        )
        .expect("encode first block");
        let report =
            write_compact_blocks(&mut store.connection, Arm::LookupOnly, &handle, &[block1])
                .expect("write first block");
        assert_eq!(report.inserted_blocks, 1);
        assert_eq!(report.inserted_records, 2);
        assert_eq!(
            validate_arm(&store.connection, Arm::LookupOnly)
                .expect("validate lookup arm")
                .records,
            2
        );

        assert_eq!(
            encode_compact_block(
                &auth,
                2,
                &[entry_for(&records[0], 2, 0), entry_for(&records[0], 2, 1)],
                false,
            ),
            Err(D10Error::DuplicateInBatch)
        );

        let mut changed = records[0].clone();
        changed.observation.kind = ObservationKind::Tool {
            category: "other".to_owned(),
            result: "changed".to_owned(),
            operation: None,
        };
        changed.payload = serde_json::to_vec(&changed.observation).expect("changed payload");
        changed.event_digest = sha256(&changed.payload);
        let key_conflict = encode_compact_block(&auth, 2, &[entry_for(&changed, 2, 0)], false)
            .expect("encode conflicting digest candidate");
        assert_eq!(
            write_compact_blocks(
                &mut store.connection,
                Arm::LookupOnly,
                &handle,
                &[key_conflict],
            ),
            Err(D10Error::KeyConflict)
        );

        let mut external_conflict = records[0].clone();
        external_conflict.observation.event_id = "fixture-event-different".to_owned();
        external_conflict.payload = records[0].payload.clone();
        external_conflict.event_digest = records[0].event_digest;
        let external_conflict =
            encode_compact_block(&auth, 2, &[entry_for(&external_conflict, 2, 0)], false)
                .expect("encode external bytes conflict candidate");
        assert_eq!(
            write_compact_blocks(
                &mut store.connection,
                Arm::LookupOnly,
                &handle,
                &[external_conflict],
            ),
            Err(D10Error::ExternalBytesConflict)
        );

        let third = sample_record(0, 2, TEST_SESSION, 0);
        let reused_block = encode_compact_block(&auth, 1, &[entry_for(&third, 1, 0)], false)
            .expect("encode slot conflict candidate");
        let reused_result = write_compact_blocks(
            &mut store.connection,
            Arm::LookupOnly,
            &handle,
            &[reused_block],
        );
        assert!(matches!(reused_result, Err(D10Error::Sqlite(_))));

        let lookup_duplicate_slot = store
            .connection
            .execute(
                "INSERT INTO d10_lookup_replay
                 (source_key, event_id, revision, event_digest, record_digest, state,
                  block_id, record_ordinal)
                 SELECT source_key, 'lookup-duplicate-slot', revision, zeroblob(32),
                        record_digest, state, block_id, record_ordinal
                 FROM d10_lookup_replay LIMIT 1",
                [],
            )
            .expect_err("lookup slot uniqueness must fail");
        assert!(matches!(
            lookup_duplicate_slot,
            rusqlite::Error::SqliteFailure(_, _)
        ));

        let lookup_missing_block = store
            .connection
            .execute(
                "INSERT INTO d10_lookup_replay
                 (source_key, event_id, revision, event_digest, record_digest, state,
                  block_id, record_ordinal)
                 SELECT source_key, 'lookup-missing-block', revision, zeroblob(32),
                        record_digest, state, 9999, 77
                 FROM d10_lookup_replay LIMIT 1",
                [],
            )
            .expect_err("lookup missing block FK must fail");
        assert!(matches!(
            lookup_missing_block,
            rusqlite::Error::SqliteFailure(_, _)
        ));

        let summary = validate_arm(&store.connection, Arm::LookupOnly)
            .expect("validate lookup arm after rejected writes");
        assert_eq!(summary.blocks, 1);
        assert_eq!(summary.records, 2);
    }

    #[test]
    fn v2_d10_replay() {
        let root = TempRoot::new("replay").expect("temp root");
        let records = vec![
            sample_record(0, 0, TEST_SESSION, 0),
            sample_record(0, 1, TEST_SESSION, 0),
            sample_record(1, 0, TEST_SESSION, 0),
            sample_record(1, 1, TEST_SESSION, 0),
        ];
        let arms = [
            Arm::Original,
            Arm::LookupOnly,
            Arm::InlineReplay,
            Arm::InlineReplayTimeIndex,
        ];
        for arm in arms {
            let mut store =
                build_full_store(&root, arm.as_str(), arm, &records).expect("build replay arm");
            let summary = validate_arm(&store.connection, arm).expect("validate replay arm");
            assert_eq!(summary.blocks, 2);
            assert_eq!(summary.records, 4);

            if arm == Arm::Original {
                let grants = source_plan_grants(&store.connection);
                let plan = build_fixture_plan(&records, &grants).expect("original plan");
                let retry = write_original_plan(&mut store.connection, &plan);
                assert!(matches!(retry, Err(D10Error::Sqlite(_))));
                assert_eq!(
                    validate_arm(&store.connection, Arm::Original)
                        .expect("original unchanged after duplicate retry")
                        .records,
                    4
                );
            } else {
                let mut replayed_blocks = 0usize;
                let mut replayed_records = 0usize;
                for (source_index, source_id) in SOURCES.iter().enumerate() {
                    let mut block_ids = Vec::new();
                    {
                        let mut statement = store
                            .connection
                            .prepare(
                                "SELECT block_id FROM d10_compact_blocks
                                 WHERE source_key = ?1 ORDER BY block_id",
                            )
                            .expect("prepare compact block ids");
                        let rows = statement
                            .query_map([(source_index + 1) as i64], |row| row.get::<_, i64>(0))
                            .expect("query compact block ids");
                        for row in rows {
                            block_ids.push(row.expect("block id row"));
                        }
                    }
                    let mut replay_blocks = Vec::new();
                    for block_id in &block_ids {
                        let decoded = read_compact_block_persisted(&store.connection, *block_id)
                            .expect("decode stored block");
                        let handle = grant_handle(&store.connection, source_index, None);
                        let base =
                            authenticate_grant(&store.connection, &handle).expect("base auth");
                        let auth = base
                            .with_session(decoded.owner.session_id().map(str::to_owned))
                            .expect("owner auth");
                        let encoded = encode_compact_block(
                            &auth,
                            decoded.block_id,
                            &decoded.entries,
                            arm.has_inline_replay(),
                        )
                        .expect("re-encode stored block");
                        replayed_records += encoded.entries.len();
                        replay_blocks.push(encoded);
                    }
                    if !replay_blocks.is_empty() {
                        let handle = grant_handle(&store.connection, source_index, None);
                        let report = write_compact_blocks(
                            &mut store.connection,
                            arm,
                            &handle,
                            &replay_blocks,
                        )
                        .expect("exact replay is idempotent");
                        assert_eq!(report.inserted_blocks, 0);
                        assert_eq!(report.inserted_records, 0);
                        assert_eq!(report.replayed_blocks, block_ids.len());
                        replayed_blocks += report.replayed_blocks;
                        assert_eq!(
                            report.replayed_records,
                            replay_blocks
                                .iter()
                                .map(|block| block.entries.len())
                                .sum::<usize>()
                        );
                    }
                    let _ = source_id;
                }
                assert_eq!(replayed_blocks, 2);
                assert_eq!(replayed_records, 4);
                assert_eq!(
                    validate_arm(&store.connection, arm)
                        .expect("unchanged after replay")
                        .records,
                    4
                );

                let decoded =
                    read_compact_block_persisted(&store.connection, 1).expect("decode block one");
                let handle = grant_handle(&store.connection, 0, None);
                let base = authenticate_grant(&store.connection, &handle).expect("base auth");
                let auth = base
                    .with_session(decoded.owner.session_id().map(str::to_owned))
                    .expect("owner auth");
                let new_record = sample_record(0, 100, TEST_SESSION, 0);
                let partial = encode_compact_block(
                    &auth,
                    3,
                    &[entry_for(&records[0], 3, 0), entry_for(&new_record, 3, 1)],
                    arm.has_inline_replay(),
                )
                .expect("encode partial replay candidate");
                assert_eq!(
                    write_compact_blocks(&mut store.connection, arm, &handle, &[partial],),
                    Err(D10Error::PartialReplay)
                );
                assert_eq!(
                    validate_arm(&store.connection, arm)
                        .expect("unchanged after partial replay")
                        .blocks,
                    2
                );

                let correction = sample_record(0, 0, TEST_SESSION, 1);
                let correction_entry = entry_for(&correction, 3, 0);
                let correction_envelope_bytes = correction_entry.envelope_bytes.clone();
                let correction_block =
                    encode_compact_block(&auth, 3, &[correction_entry], arm.has_inline_replay())
                        .expect("encode correction block");
                let report =
                    write_compact_blocks(&mut store.connection, arm, &handle, &[correction_block])
                        .expect("new revision correction inserts");
                assert_eq!(report.inserted_blocks, 1);
                assert_eq!(report.inserted_records, 1);
                let summary = validate_arm(&store.connection, arm).expect("valid after correction");
                assert_eq!(summary.blocks, 3);
                assert_eq!(summary.records, 5);

                let lookup_handle = grant_handle(&store.connection, 0, Some(TEST_SESSION));
                let old = exact_lookup(
                    &store.connection,
                    arm,
                    &lookup_handle,
                    1,
                    "fixture-event-000000000",
                    0,
                )
                .expect("revision zero remains");
                let new_revision = exact_lookup(
                    &store.connection,
                    arm,
                    &lookup_handle,
                    1,
                    "fixture-event-000000000",
                    1,
                )
                .expect("revision one correction");
                let LocatorState::Archive {
                    block_id: old_block,
                    ..
                } = old.state
                else {
                    panic!("old locator archived");
                };
                let LocatorState::Archive {
                    block_id: new_block,
                    record_ordinal: new_ordinal,
                    record_digest: new_digest,
                } = new_revision.state
                else {
                    panic!("new locator archived");
                };
                assert_eq!(old_block, 1);
                assert_eq!(new_block, 3);
                assert_eq!(new_ordinal, 0);
                assert_eq!(new_digest, sha256(&correction_envelope_bytes));
                assert_ne!(old.event_digest, new_revision.event_digest);
            }

            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("retired tx");
            replay_index::record_retired_event_in(&tx, SOURCES[0], "retired-event", 0, [7u8; 32])
                .expect("retired event first write");
            replay_index::record_retired_event_in(&tx, SOURCES[0], "retired-event", 0, [7u8; 32])
                .expect("retired event exact retry");
            assert_eq!(
                replay_index::prior_event_digest_in(&tx, SOURCES[0], "retired-event", 0,)
                    .expect("prior retired digest"),
                Some([7u8; 32])
            );
            let conflict = replay_index::record_retired_event_in(
                &tx,
                SOURCES[0],
                "retired-event",
                0,
                [8u8; 32],
            );
            assert!(matches!(
                conflict,
                Err(replay_index::ReplayIndexError::EventConflict { .. })
            ));
            replay_index::validate_source_integrity_in(&tx, SOURCES[0])
                .expect("retired mapping valid");
            tx.commit().expect("commit retired replay");
            validate_arm(&store.connection, arm).expect("valid after retired replay");
        }
    }

    impl ObservationLocator {
        fn envelope_bytes_for_test(&self) -> Vec<u8> {
            match self.state {
                LocatorState::Archive { record_digest, .. } => record_digest.to_vec(),
                _ => Vec::new(),
            }
        }
    }

    #[test]
    fn v2_d10_scope() {
        let root = TempRoot::new("scope").expect("temp root");
        let records = vec![
            sample_record(0, 0, TEST_SESSION, 0),
            sample_record(0, 1, TEST_SESSION, 0),
        ];
        let arms = [
            Arm::Original,
            Arm::LookupOnly,
            Arm::InlineReplay,
            Arm::InlineReplayTimeIndex,
        ];
        for arm in arms {
            let store =
                build_full_store(&root, arm.as_str(), arm, &records).expect("build scope arm");
            let valid = grant_handle(&store.connection, 0, Some(TEST_SESSION));
            let found = exact_lookup(
                &store.connection,
                arm,
                &valid,
                1,
                "fixture-event-000000000",
                0,
            )
            .expect("valid exact lookup");
            assert!(matches!(found.state, LocatorState::Archive { .. }));

            let wrong_session = grant_handle(&store.connection, 0, Some("session-wrong"));
            let wrong_session_lookup = exact_lookup(
                &store.connection,
                arm,
                &wrong_session,
                1,
                "fixture-event-000000000",
                0,
            );
            assert!(
                matches!(
                    wrong_session_lookup,
                    Err(D10Error::ScopeDenied) | Err(D10Error::KeyNotFound)
                ),
                "unexpected wrong-session result: {wrong_session_lookup:?}"
            );

            let other_source = grant_handle(&store.connection, 1, Some(TEST_SESSION));
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &other_source,
                    1,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::ScopeDenied)
            );
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &valid,
                    2,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::ScopeDenied)
            );
            if arm.is_compact() {
                let page = bounded_block_iterator(&store.connection, &valid, None, 8)
                    .expect("valid bounds iterator");
                assert_eq!(page.blocks.len(), 1);
                let wrong_page = bounded_block_iterator(&store.connection, &wrong_session, None, 8)
                    .expect("wrong session sees empty bounded slice");
                assert!(wrong_page.blocks.is_empty());
                assert_eq!(wrong_page.next_cursor, None);
                let other_page = bounded_block_iterator(&store.connection, &other_source, None, 8)
                    .expect("other source sees empty bounded slice");
                assert!(other_page.blocks.is_empty());
                assert_eq!(other_page.next_cursor, None);
            }

            let frame_table = if arm == Arm::Original {
                "d10_orig_blocks"
            } else {
                "d10_compact_blocks"
            };
            let saved_frame: Vec<u8> = store
                .connection
                .query_row(
                    &format!("SELECT frame FROM {frame_table} WHERE block_id = 1"),
                    [],
                    |row| row.get(0),
                )
                .expect("save valid frame");
            store
                .connection
                .execute(
                    &format!(
                        "UPDATE {frame_table}
                         SET frame = zeroblob(length(frame)) WHERE block_id = 1"
                    ),
                    [],
                )
                .expect("corrupt frame with equal length");
            let corrupt_result = exact_lookup(
                &store.connection,
                arm,
                &valid,
                1,
                "fixture-event-000000000",
                0,
            );
            assert!(
                corrupt_result.is_err()
                    && !matches!(
                        corrupt_result,
                        Err(D10Error::GrantChanged) | Err(D10Error::ScopeDenied)
                    ),
                "persisted valid grant must reach corrupted frame: {corrupt_result:?}"
            );
            if arm.is_compact() {
                let bounded_corrupt = bounded_block_iterator(&store.connection, &valid, None, 8);
                assert!(
                    bounded_corrupt.is_err()
                        && !matches!(
                            bounded_corrupt,
                            Err(D10Error::GrantChanged) | Err(D10Error::ScopeDenied)
                        ),
                    "bounded iterator must reject corrupted frame after auth: {bounded_corrupt:?}"
                );
            }
            store
                .connection
                .execute(
                    &format!("UPDATE {frame_table} SET frame = ?1 WHERE block_id = 1"),
                    params![saved_frame],
                )
                .expect("restore valid frame");
            assert!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &valid,
                    1,
                    "fixture-event-000000000",
                    0,
                )
                .is_ok()
            );

            let access_domain =
                derive_access_domain(valid.source_fingerprint, valid.epoch, valid.nonce);
            store
                .connection
                .execute(
                    "UPDATE d10_grants SET source_fingerprint = ?1
                     WHERE access_domain = ?2",
                    params![vec![0u8; 32], access_domain],
                )
                .expect("tamper persisted grant fingerprint");
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &valid,
                    1,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::GrantChanged)
            );

            let scope = ContentGrantScope::new(
                ExtensionId::parse(SOURCES[0].to_owned()).expect("extension id for scope"),
                ContentKind::PiMcpDetail,
                valid.source_fingerprint,
            );
            let rotated = persist_grant(
                &store.connection,
                &scope,
                Some(TEST_SESSION.to_owned()),
                2,
                [0x42u8; 16],
            )
            .expect("rotated grant");
            assert!(matches!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &rotated,
                    1,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::KeyNotFound) | Err(D10Error::ScopeDenied)
            ));
            if arm.is_compact() {
                let rotated_page = bounded_block_iterator(&store.connection, &rotated, None, 8)
                    .expect("changed grant sees only its own owner scope");
                assert!(rotated_page.blocks.is_empty());
                assert_eq!(rotated_page.next_cursor, None);
            }
            revoke_grant(&store.connection, &access_domain).expect("revoke old grant");
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &valid,
                    1,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::GrantChanged)
            );

            let rotated_domain =
                derive_access_domain(rotated.source_fingerprint, rotated.epoch, rotated.nonce);
            revoke_grant(&store.connection, &rotated_domain).expect("revoke rotated grant");
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    arm,
                    &rotated,
                    1,
                    "fixture-event-000000000",
                    0,
                ),
                Err(D10Error::GrantChanged)
            );
            if arm.is_compact() {
                assert_eq!(
                    bounded_block_iterator(&store.connection, &rotated, None, 8),
                    Err(D10Error::GrantChanged)
                );
            }
        }
    }

    #[test]
    fn v2_d10_bounds() {
        let root = TempRoot::new("bounds").expect("temp root");
        let mut store =
            setup_store(&root, "bounds-lookup", Arm::LookupOnly).expect("setup bounds store");
        let handle = grant_handle(&store.connection, 0, Some(TEST_SESSION));
        let base = authenticate_grant(&store.connection, &handle).expect("base auth");
        let auth = base
            .with_session(Some(TEST_SESSION.to_owned()))
            .expect("session auth");

        let records_128: Vec<FixtureRecord> = (0..COMPACT_MAX_RECORDS)
            .map(|number| sample_record(0, number, TEST_SESSION, 0))
            .collect();
        let entries_128: Vec<CompactEntry> = records_128
            .iter()
            .enumerate()
            .map(|(ordinal, record)| {
                entry_for(record, 1, u8::try_from(ordinal).expect("ordinal fits"))
            })
            .collect();
        let block1 =
            encode_compact_block(&auth, 1, &entries_128, false).expect("128 records fit block");
        assert_eq!(block1.record_count, COMPACT_MAX_RECORDS);
        let report =
            write_compact_blocks(&mut store.connection, Arm::LookupOnly, &handle, &[block1])
                .expect("write 128-record block");
        assert_eq!(report.inserted_records, 128);
        assert_eq!(
            validate_arm(&store.connection, Arm::LookupOnly)
                .expect("validate 128 records")
                .records,
            128
        );

        let records_129: Vec<FixtureRecord> = (0..=COMPACT_MAX_RECORDS)
            .map(|number| sample_record(0, number, TEST_SESSION, 0))
            .collect();
        let entries_129: Vec<CompactEntry> = records_129
            .iter()
            .enumerate()
            .map(|(ordinal, record)| entry_for(record, 2, u8::try_from(ordinal).unwrap_or(u8::MAX)))
            .collect();
        assert_eq!(
            encode_compact_block(&auth, 2, &entries_129, false),
            Err(D10Error::TooManyRecords {
                count: 129,
                limit: 128,
            })
        );
        assert_eq!(
            encode_or_keep_hot(&auth, 2, &entries_129, false),
            Err(D10Error::TooManyRecords {
                count: 129,
                limit: 128,
            }),
            "a 129-record candidate is a hard input error, not a hot-routing case"
        );

        let mut oversized = sample_record(0, 500, TEST_SESSION, 0);
        oversized.payload.clear();
        oversized.event_digest = sha256(&[]);
        let envelope_overhead = record_envelope(&oversized)
            .encode()
            .expect("empty payload envelope")
            .len();
        let max_payload_len = evidence_envelope::MAX_ENVELOPE_BYTES - envelope_overhead;
        oversized.payload = vec![b'x'; max_payload_len];
        oversized.event_digest = sha256(&oversized.payload);
        let oversized_envelope = record_envelope(&oversized)
            .encode()
            .expect("maximum envelope fits D01 envelope cap");
        assert_eq!(
            oversized_envelope.len(),
            evidence_envelope::MAX_ENVELOPE_BYTES
        );
        let oversized_entry = entry_for(&oversized, 2, 0);
        let outcome = encode_or_keep_hot(&auth, 2, &[oversized_entry], false)
            .expect("oversized candidate routes hot");
        match outcome {
            BoundedEncodeOutcome::StayedHot {
                records,
                combined_bytes,
                limit,
                hot_records,
                hot_bytes,
            } => {
                assert_eq!(records.len(), 1);
                assert_eq!(records[0].event_id, "fixture-event-000000500");
                assert_eq!(records[0].envelope_bytes.len(), oversized_envelope.len());
                assert_eq!(limit, COMPACT_MAX_UNCOMPRESSED_BYTES);
                assert!(combined_bytes > COMPACT_MAX_UNCOMPRESSED_BYTES);
                assert_eq!(hot_records, 1);
                assert_eq!(hot_bytes, oversized_envelope.len());
            }
            BoundedEncodeOutcome::Encoded(_) => {
                panic!("record whose combined metadata+record exceeds cap must stay hot")
            }
        }
        let block_count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM d10_compact_blocks", [], |row| {
                row.get(0)
            })
            .expect("count blocks");
        assert_eq!(
            block_count, 1,
            "oversized record is not inserted as a block"
        );

        let mut extra_blocks = Vec::new();
        for (offset, block_id) in [2i64, 3i64].into_iter().enumerate() {
            let records: Vec<FixtureRecord> = (0..2)
                .map(|inner| sample_record(0, 1_000 + offset * 2 + inner, TEST_SESSION, 0))
                .collect();
            let entries: Vec<CompactEntry> = records
                .iter()
                .enumerate()
                .map(|(ordinal, record)| {
                    entry_for(
                        record,
                        block_id,
                        u8::try_from(ordinal).expect("ordinal fits"),
                    )
                })
                .collect();
            extra_blocks.push(
                encode_compact_block(&auth, block_id, &entries, false)
                    .expect("encode extra bounded block"),
            );
        }
        let report = write_compact_blocks(
            &mut store.connection,
            Arm::LookupOnly,
            &handle,
            &extra_blocks,
        )
        .expect("write extra bounded blocks");
        assert_eq!(report.inserted_blocks, 2);
        assert_eq!(report.inserted_records, 4);
        let summary =
            validate_arm(&store.connection, Arm::LookupOnly).expect("validate bounded fixture");
        assert_eq!(summary.blocks, 3);
        assert_eq!(summary.records, 132);

        assert_eq!(
            bounded_block_iterator(&store.connection, &handle, None, 0),
            Err(D10Error::InvalidLimit("block iterator limit must be 1..=8"))
        );
        assert_eq!(
            bounded_block_iterator(&store.connection, &handle, None, 9),
            Err(D10Error::InvalidLimit("block iterator limit must be 1..=8"))
        );
        assert_eq!(
            bounded_block_iterator(&store.connection, &handle, Some(0), 2),
            Err(D10Error::InvalidLimit(
                "block iterator cursor must be positive"
            ))
        );

        let page1 =
            bounded_block_iterator(&store.connection, &handle, None, 2).expect("bounded page one");
        assert_eq!(
            page1
                .blocks
                .iter()
                .map(|block| block.block_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(page1.next_cursor, Some(2));
        assert!(
            page1
                .blocks
                .iter()
                .all(|block| block.entries.len() <= COMPACT_MAX_RECORDS)
        );
        let page2 = bounded_block_iterator(&store.connection, &handle, page1.next_cursor, 2)
            .expect("bounded page two");
        assert_eq!(
            page2
                .blocks
                .iter()
                .map(|block| block.block_id)
                .collect::<Vec<_>>(),
            vec![3]
        );
        assert_eq!(page2.next_cursor, None);
        let page3 = bounded_block_iterator(&store.connection, &handle, Some(3), 2)
            .expect("bounded page after end");
        assert!(page3.blocks.is_empty());
        assert_eq!(page3.next_cursor, None);
        let max_page =
            bounded_block_iterator(&store.connection, &handle, None, 8).expect("max bounded page");
        assert_eq!(max_page.blocks.len(), 3);
        assert_eq!(max_page.next_cursor, None);
    }
    #[test]
    fn v2_d10_inline_replay_lookup() {
        let root = TempRoot::new("inline-replay-lookup").expect("temp root");
        let records = [
            sample_record(0, 10, TEST_SESSION, 0),
            sample_record(0, 11, TEST_SESSION, 0),
            sample_record(0, 12, TEST_SESSION, 0),
            sample_record(0, 13, TEST_SESSION, 0),
        ];
        let block_specs: [&[usize]; 3] = [&[0], &[1, 2], &[3]];
        let expected_slots = [(0usize, 1i64, 0usize), (1, 2, 0), (2, 2, 1), (3, 3, 0)];
        for arm in [Arm::InlineReplay, Arm::InlineReplayTimeIndex] {
            let mut store = setup_store(&root, &format!("inline-replay-{}", arm.as_str()), arm)
                .expect("setup inline replay store");
            let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
            let lookup_handle = grant_handle(&store.connection, 0, Some(TEST_SESSION));
            let mut blocks = Vec::new();
            for (block_index, record_indexes) in block_specs.iter().enumerate() {
                let block_id = (block_index + 1) as i64;
                let entries: Vec<CompactEntry> = record_indexes
                    .iter()
                    .enumerate()
                    .map(|(ordinal, record_index)| {
                        entry_for(
                            &records[*record_index],
                            block_id,
                            u8::try_from(ordinal).expect("ordinal fits"),
                        )
                    })
                    .collect();
                blocks.push(
                    encode_compact_block(&auth, block_id, &entries, true)
                        .expect("encode inline replay block"),
                );
            }
            let report = write_compact_blocks(&mut store.connection, arm, &handle, &blocks)
                .expect("write inline replay blocks");
            assert_eq!(report.inserted_blocks, 3);
            assert_eq!(report.inserted_records, 4);
            assert_eq!(
                validate_arm(&store.connection, arm)
                    .expect("validate inline replay store")
                    .records,
                4
            );
            for (record_index, expected_block, expected_ordinal) in expected_slots {
                let record = &records[record_index];
                let locator = exact_lookup(
                    &store.connection,
                    arm,
                    &lookup_handle,
                    1,
                    &record.observation.event_id,
                    record.observation.revision,
                )
                .expect("multi-block replay lookup");
                match locator.state {
                    LocatorState::Archive {
                        block_id,
                        record_ordinal,
                        ..
                    } => assert_eq!(
                        (block_id, usize::from(record_ordinal)),
                        (expected_block, expected_ordinal),
                        "replay lookup slot for record {record_index}"
                    ),
                    other => panic!("replay lookup returned non-archive state {other:?}"),
                }
            }
            if arm.has_time_index() {
                let time_rows: i64 = store
                    .connection
                    .query_row("SELECT COUNT(*) FROM d10_time_index", [], |row| row.get(0))
                    .expect("count time index rows");
                assert_eq!(time_rows, 4);
                store
                    .connection
                    .execute(
                        "UPDATE d10_time_index
                         SET observed_at_unix_ns = observed_at_unix_ns + 1
                         WHERE source_key = 1 AND event_id = ?1 AND revision = 0",
                        params![records[2].observation.event_id],
                    )
                    .expect("corrupt time index observation");
                assert_eq!(
                    exact_lookup(
                        &store.connection,
                        arm,
                        &lookup_handle,
                        1,
                        &records[2].observation.event_id,
                        0,
                    ),
                    Err(D10Error::Corrupt(
                        "time index row differs from decoded locator"
                    )),
                    "time index corruption must not silently fall back to a block scan"
                );
                store
                    .connection
                    .execute(
                        "DELETE FROM d10_time_index
                         WHERE source_key = 1 AND event_id = ?1 AND revision = 0",
                        params![records[3].observation.event_id],
                    )
                    .expect("delete time index row");
                assert_eq!(
                    exact_lookup(
                        &store.connection,
                        arm,
                        &lookup_handle,
                        1,
                        &records[3].observation.event_id,
                        0,
                    ),
                    Err(D10Error::KeyNotFound),
                    "time index lookup must be the distinct lookup path"
                );
            } else {
                let decoded = read_compact_block_persisted(&store.connection, 2)
                    .expect("decode second replay block");
                let replay = decoded
                    .inline_replay
                    .as_ref()
                    .expect("decoded replay metadata retained");
                assert_eq!(replay.len(), 2);
                assert_eq!(
                    inline_replay_ordinal(&decoded, &records[1].observation.event_id, 0),
                    Ok(Some(0))
                );
                assert_eq!(
                    inline_replay_ordinal(&decoded, &records[2].observation.event_id, 0),
                    Ok(Some(1))
                );

                let mut missing_metadata = decoded.clone();
                missing_metadata.inline_replay = None;
                assert_eq!(
                    inline_replay_ordinal(&missing_metadata, &records[2].observation.event_id, 0),
                    Err(D10Error::Corrupt(
                        "decoded inline replay metadata is missing"
                    ))
                );

                let mut dropped = decoded.clone();
                dropped
                    .inline_replay
                    .as_mut()
                    .expect("replay map")
                    .remove(&(records[2].observation.event_id.as_bytes().to_vec(), 0));
                assert_eq!(
                    inline_replay_ordinal(&dropped, &records[2].observation.event_id, 0),
                    Ok(None),
                    "lookup uses the decoded replay key map rather than scanning entries"
                );
                let unresolved_blocks = [dropped];
                let unresolved = resolve_inline_replay_lookup(
                    &unresolved_blocks,
                    &records[2].observation.event_id,
                    0,
                )
                .expect("resolved corrupted replay blocks");
                assert!(
                    unresolved.is_none(),
                    "a dropped inline replay key must not be recovered by scanning entries"
                );

                let mut altered = decoded.clone();
                altered
                    .inline_replay
                    .as_mut()
                    .expect("replay map")
                    .insert((records[2].observation.event_id.as_bytes().to_vec(), 0), 0);
                let altered_blocks = [altered];
                let (found_block, ordinal) = resolve_inline_replay_lookup(
                    &altered_blocks,
                    &records[2].observation.event_id,
                    0,
                )
                .expect("resolved altered replay map")
                .expect("altered key still present");
                assert_eq!(ordinal, 0);
                assert_eq!(
                    verify_exact_entry(
                        found_block,
                        ordinal,
                        &records[2].observation.event_id,
                        0,
                        None,
                        None,
                    ),
                    Err(D10Error::Corrupt(
                        "exact lookup block slot differs from key"
                    ))
                );
            }
        }
    }

    #[test]
    fn v2_d10_missing_batch_rejected() {
        let root = TempRoot::new("missing-batch").expect("temp root");
        for arm in [
            Arm::LookupOnly,
            Arm::InlineReplay,
            Arm::InlineReplayTimeIndex,
        ] {
            let mut store = setup_store(&root, &format!("missing-batch-{}", arm.as_str()), arm)
                .expect("setup missing batch store");
            let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
            let mut record = sample_record(0, 0, TEST_SESSION, 0);
            record.history_sequence = 999;
            let entry = entry_for(&record, 1, 0);
            let block = encode_compact_block(&auth, 1, &[entry], arm.has_inline_replay())
                .expect("encode missing batch candidate");
            assert_eq!(
                write_compact_blocks(&mut store.connection, arm, &handle, &[block]),
                Err(D10Error::Corrupt(
                    "locator references a missing batch sequence"
                )),
                "compact arm {arm:?} must reject a missing history batch"
            );
            let blocks: i64 = store
                .connection
                .query_row("SELECT COUNT(*) FROM d10_compact_blocks", [], |row| {
                    row.get(0)
                })
                .expect("count compact blocks");
            assert_eq!(blocks, 0);
            if arm.has_external_lookup() {
                let lookup_rows: i64 = store
                    .connection
                    .query_row("SELECT COUNT(*) FROM d10_lookup_replay", [], |row| {
                        row.get(0)
                    })
                    .expect("count lookup rows");
                assert_eq!(lookup_rows, 0);
            }
            if arm.has_time_index() {
                let time_rows: i64 = store
                    .connection
                    .query_row("SELECT COUNT(*) FROM d10_time_index", [], |row| row.get(0))
                    .expect("count time rows");
                assert_eq!(time_rows, 0);
            }
            let summary = validate_arm(&store.connection, arm).expect("validate empty store");
            assert_eq!(summary.blocks, 0);
            assert_eq!(summary.records, 0);
        }

        let mut store = setup_store(&root, "missing-batch-lookup", Arm::LookupOnly)
            .expect("setup lookup missing batch store");
        let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
        let lookup_handle = grant_handle(&store.connection, 0, Some(TEST_SESSION));
        let record = sample_record(0, 1, TEST_SESSION, 0);
        let block = encode_compact_block(&auth, 1, &[entry_for(&record, 1, 0)], false)
            .expect("encode valid batch candidate");
        write_compact_blocks(&mut store.connection, Arm::LookupOnly, &handle, &[block])
            .expect("write valid block before batch removal");
        store
            .connection
            .execute(
                "DELETE FROM d10_batches WHERE source_key = ?1 AND sequence = ?2",
                params![record.source_key, record.history_sequence as i64],
            )
            .expect("delete batch referenced only by compact prototype metadata");
        assert_eq!(
            exact_lookup(
                &store.connection,
                Arm::LookupOnly,
                &lookup_handle,
                1,
                &record.observation.event_id,
                0,
            ),
            Err(D10Error::Corrupt(
                "locator references a missing batch sequence"
            )),
            "exact lookup must re-check batch existence"
        );
    }

    #[test]
    fn v2_d10_hot_admission_and_transition() {
        let root = TempRoot::new("hot-admission").expect("temp root");
        let mut store =
            setup_store(&root, "hot-admission", Arm::LookupOnly).expect("setup hot store");
        let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
        let lookup_handle = grant_handle(&store.connection, 0, Some(TEST_SESSION));
        let oversized = oversized_fixture_record(500);
        let oversized_entry = entry_for(&oversized, 1, 0);
        let outcome = encode_or_keep_hot(&auth, 1, &[oversized_entry], false)
            .expect("oversized record routes hot");
        let (mut batch, combined_bytes, limit, hot_records, hot_bytes) = match outcome {
            BoundedEncodeOutcome::StayedHot {
                records,
                combined_bytes,
                limit,
                hot_records,
                hot_bytes,
            } => (records, combined_bytes, limit, hot_records, hot_bytes),
            BoundedEncodeOutcome::Encoded(_) => {
                panic!("oversized record must stay hot")
            }
        };
        assert_eq!(hot_records, 1);
        assert_eq!(limit, COMPACT_MAX_UNCOMPRESSED_BYTES);
        assert!(combined_bytes > COMPACT_MAX_UNCOMPRESSED_BYTES);
        assert_eq!(hot_bytes, batch[0].envelope_bytes.len());
        let small = sample_record(0, 501, TEST_SESSION, 0);
        let small_hot = hot_record_for(&small);
        let expected_hot_bytes = hot_bytes + small_hot.envelope_bytes.len();
        batch.push(small_hot);
        let report = write_hot_records(&mut store.connection, Arm::LookupOnly, &handle, &batch)
            .expect("admit hot records");
        assert_eq!(report.inserted_blocks, 0);
        assert_eq!(report.inserted_records, 0);
        assert_eq!(report.replayed_blocks, 0);
        assert_eq!(report.replayed_records, 0);
        assert_eq!(report.hot_records, 2);
        assert_eq!(report.hot_bytes, expected_hot_bytes);
        for record in [&oversized, &small] {
            let (state, record_digest, block_id, record_ordinal): (
                String,
                Option<Vec<u8>>,
                Option<i64>,
                Option<i64>,
            ) = store
                .connection
                .query_row(
                    "SELECT state, record_digest, block_id, record_ordinal
                     FROM d10_lookup_replay
                     WHERE source_key = 1 AND event_id = ?1 AND revision = 0",
                    params![record.observation.event_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .expect("hot lookup row");
            assert_eq!(state, "hot");
            assert!(record_digest.is_none());
            assert!(block_id.is_none());
            assert!(record_ordinal.is_none());
            assert_eq!(
                exact_lookup(
                    &store.connection,
                    Arm::LookupOnly,
                    &lookup_handle,
                    1,
                    &record.observation.event_id,
                    0,
                ),
                Err(D10Error::NotArchived)
            );
        }
        let summary = validate_arm(&store.connection, Arm::LookupOnly)
            .expect("validate hot-only lookup store");
        assert_eq!(summary.blocks, 0);
        assert_eq!(summary.records, 0);
        let repeat = write_hot_records(&mut store.connection, Arm::LookupOnly, &handle, &batch)
            .expect("repeat hot admission");
        assert_eq!(repeat.hot_records, 0);
        assert_eq!(repeat.hot_bytes, 0);

        let mut inline_store =
            setup_store(&root, "hot-inline", Arm::InlineReplay).expect("setup inline hot store");
        let (inline_handle, _) = session_auth(&inline_store.connection, 0, TEST_SESSION);
        assert_eq!(
            write_hot_records(
                &mut inline_store.connection,
                Arm::InlineReplay,
                &inline_handle,
                &[hot_record_for(&small)],
            ),
            Err(D10Error::InvalidInput(
                "persisted hot admission requires the lookup-only arm"
            ))
        );

        let mut transition =
            setup_store(&root, "hot-transition", Arm::LookupOnly).expect("setup transition store");
        let (handle, auth) = session_auth(&transition.connection, 0, TEST_SESSION);
        let lookup_handle = grant_handle(&transition.connection, 0, Some(TEST_SESSION));
        let original = sample_record(0, 700, TEST_SESSION, 0);
        let hot = hot_record_for(&original);
        let hot_report = write_hot_records(
            &mut transition.connection,
            Arm::LookupOnly,
            &handle,
            std::slice::from_ref(&hot),
        )
        .expect("admit transition hot row");
        assert_eq!(hot_report.hot_records, 1);
        assert_eq!(hot_report.hot_bytes, hot.envelope_bytes.len());
        assert_eq!(
            exact_lookup(
                &transition.connection,
                Arm::LookupOnly,
                &lookup_handle,
                1,
                &original.observation.event_id,
                0,
            ),
            Err(D10Error::NotArchived)
        );

        let mut changed = original.clone();
        changed.observation.kind = ObservationKind::Tool {
            category: "other".to_owned(),
            result: "changed".to_owned(),
            operation: None,
        };
        changed.payload = serde_json::to_vec(&changed.observation).expect("changed payload");
        changed.event_digest = sha256(&changed.payload);
        let conflicting = encode_compact_block(&auth, 1, &[entry_for(&changed, 1, 0)], false)
            .expect("encode conflicting compact block");
        assert_eq!(
            write_compact_blocks(
                &mut transition.connection,
                Arm::LookupOnly,
                &handle,
                &[conflicting],
            ),
            Err(D10Error::KeyConflict)
        );
        assert_eq!(
            validate_arm(&transition.connection, Arm::LookupOnly)
                .expect("validate after rejected hot transition")
                .records,
            0
        );
        assert_eq!(
            exact_lookup(
                &transition.connection,
                Arm::LookupOnly,
                &lookup_handle,
                1,
                &original.observation.event_id,
                0,
            ),
            Err(D10Error::NotArchived)
        );

        let archive_block = encode_compact_block(&auth, 1, &[entry_for(&original, 1, 0)], false)
            .expect("encode archive transition block");
        let transition_report = write_compact_blocks(
            &mut transition.connection,
            Arm::LookupOnly,
            &handle,
            &[archive_block],
        )
        .expect("transition hot row to archive");
        assert_eq!(transition_report.inserted_blocks, 1);
        assert_eq!(transition_report.inserted_records, 1);
        let locator = exact_lookup(
            &transition.connection,
            Arm::LookupOnly,
            &lookup_handle,
            1,
            &original.observation.event_id,
            0,
        )
        .expect("lookup after archive transition");
        match locator.state {
            LocatorState::Archive {
                block_id,
                record_ordinal,
                record_digest,
            } => {
                assert_eq!(block_id, 1);
                assert_eq!(record_ordinal, 0);
                let expected_digest = sha256(
                    &record_envelope(&original)
                        .encode()
                        .expect("transition envelope"),
                );
                assert_eq!(record_digest, expected_digest);
            }
            other => panic!("expected archived locator, got {other:?}"),
        }
        let (state, record_digest, block_id, record_ordinal): (
            String,
            Option<Vec<u8>>,
            Option<i64>,
            Option<i64>,
        ) = transition
            .connection
            .query_row(
                "SELECT state, record_digest, block_id, record_ordinal
                 FROM d10_lookup_replay
                 WHERE source_key = 1 AND event_id = ?1 AND revision = 0",
                params![original.observation.event_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("transitioned lookup row");
        assert_eq!(state, "archive");
        assert!(record_digest.is_some());
        assert_eq!(block_id, Some(1));
        assert_eq!(record_ordinal, Some(0));
        assert_eq!(
            write_hot_records(&mut transition.connection, Arm::LookupOnly, &handle, &[hot]),
            Err(D10Error::KeyConflict),
            "archived rows cannot be re-admitted as hot"
        );
        assert_eq!(
            validate_arm(&transition.connection, Arm::LookupOnly)
                .expect("validate transitioned store")
                .records,
            1
        );
    }

    #[test]
    fn v2_d10_debug_redaction() {
        let root = TempRoot::new("debug-redaction").expect("temp root");
        let mut store =
            setup_store(&root, "debug-redaction", Arm::LookupOnly).expect("setup redaction store");
        let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
        let record = sample_record(0, 900, TEST_SESSION, 0);
        let entry = entry_for(&record, 1, 0);
        let block = encode_compact_block(&auth, 1, std::slice::from_ref(&entry), false)
            .expect("encode redaction block");
        write_compact_blocks(
            &mut store.connection,
            Arm::LookupOnly,
            &handle,
            std::slice::from_ref(&block),
        )
        .expect("write redaction block");
        let decoded =
            read_compact_block_persisted(&store.connection, 1).expect("decode redaction block");
        let header =
            parse_fixed_and_variable_header(&auth, 1, &block.frame).expect("redaction header");
        let hot = hot_record_for(&record);

        let header_debug = format!("{header:?}");
        assert!(header_debug.contains("[REDACTED]"));
        assert!(header_debug.contains("compressed_len_bytes"));
        assert!(!header_debug.contains(&format!(
            "{:?}",
            &block.frame[block.header_len..block.header_len + 8]
        )));

        let entry_debug = format!("{entry:?}");
        assert!(entry_debug.contains("[REDACTED]"));
        assert!(entry_debug.contains(&format!(
            "envelope_bytes_len: {}",
            entry.envelope_bytes.len()
        )));
        assert!(!entry_debug.contains(&format!("{:?}", entry.envelope_bytes)));

        let encoded_debug = format!("{block:?}");
        assert!(encoded_debug.contains("[REDACTED]"));
        assert!(encoded_debug.contains(&format!("frame_len: {}", block.frame.len())));
        assert!(!encoded_debug.contains(&format!("{:?}", block.frame)));

        let decoded_debug = format!("{decoded:?}");
        assert!(decoded_debug.contains("[REDACTED]"));
        assert!(!decoded_debug.contains(&format!("{:?}", entry.envelope_bytes)));

        let hot_debug = format!("{hot:?}");
        assert!(hot_debug.contains("[REDACTED]"));
        assert!(hot_debug.contains(&format!("envelope_bytes_len: {}", hot.envelope_bytes.len())));
        assert!(!hot_debug.contains(&format!("{:?}", hot.envelope_bytes)));
    }

    #[test]
    fn v2_d10_malformed_frame_negative_controls() {
        let root = TempRoot::new("malformed-frame").expect("temp root");
        let mut store = setup_store(&root, "malformed-frame", Arm::InlineReplayTimeIndex)
            .expect("setup malformed frame store");
        let (handle, auth) = session_auth(&store.connection, 0, TEST_SESSION);
        let records = [
            sample_record(0, 0, TEST_SESSION, 0),
            sample_record(0, 1, TEST_SESSION, 0),
        ];
        let entries = vec![entry_for(&records[0], 1, 0), entry_for(&records[1], 1, 1)];
        let base_block = encode_compact_block(&auth, 1, &entries, true)
            .expect("encode valid inline replay baseline");
        let base_frame = base_block.frame.clone();
        let base_payload = decode_frame_payload(&auth, 1, &base_frame);
        let base_decoded =
            decode_compact_frame(&auth, 1, &base_frame).expect("decode baseline frame");
        let header_len = base_block.header_len;
        let compressed_start = header_len;
        assert!(base_block.compressed_len > 16);
        let replay_start = base_decoded.layout.header_prefix
            + base_decoded.layout.dictionaries
            + base_decoded.layout.times
            + base_decoded.layout.entries;
        assert!(base_decoded.layout.inline_replay > 2);
        let replay_count =
            u16::from_le_bytes([base_payload[replay_start], base_payload[replay_start + 1]]);
        assert_eq!(replay_count, 2);
        let replay_record_len = (base_decoded.layout.inline_replay - 2) / 2;

        let replay_tamper = |mutate: &dyn Fn(&mut Vec<u8>)| -> Vec<u8> {
            let mut payload = base_payload.clone();
            mutate(&mut payload);
            rebuild_frame_payload(&auth, 1, &base_frame, &payload, None)
        };

        let mut cases: Vec<(&str, Vec<u8>, D10Error)> = Vec::new();

        let mut short = base_frame.clone();
        short.truncate(40);
        cases.push(("truncate-short-header", short, D10Error::Truncated));

        let mut tail_truncated = base_frame.clone();
        tail_truncated.pop();
        cases.push(("truncate-frame-tail", tail_truncated, D10Error::Truncated));

        let mut f = base_frame.clone();
        f[0] ^= 1;
        cases.push(("magic", f, D10Error::Corrupt("compact magic")));

        let mut f = base_frame.clone();
        f[8] = COMPACT_VERSION + 1;
        cases.push((
            "frame-version",
            f,
            D10Error::Corrupt("unsupported compact frame version"),
        ));

        let mut f = base_frame.clone();
        f[9] = COMPACT_CODEC + 1;
        cases.push(("codec", f, D10Error::Corrupt("unsupported compact codec")));

        let mut f = base_frame.clone();
        f[10] = 3;
        cases.push(("flags", f, D10Error::Corrupt("unsupported compact flags")));

        let mut f = base_frame.clone();
        f[11] = 1;
        cases.push((
            "reserved-byte",
            f,
            D10Error::Corrupt("nonzero reserved header byte"),
        ));

        let mut f = base_frame.clone();
        f[12..14].copy_from_slice(&(COMPACT_META_VERSION + 1).to_le_bytes());
        cases.push((
            "metadata-version",
            f,
            D10Error::Corrupt("unsupported metadata version"),
        ));

        let mut f = base_frame.clone();
        f[14..16].copy_from_slice(&0u16.to_le_bytes());
        cases.push((
            "record-count-zero",
            f,
            D10Error::Corrupt("record count exceeds the 128-record cap"),
        ));

        let mut f = base_frame.clone();
        f[14..16].copy_from_slice(&((COMPACT_MAX_RECORDS as u16) + 1).to_le_bytes());
        cases.push((
            "record-count-over-cap",
            f,
            D10Error::Corrupt("record count exceeds the 128-record cap"),
        ));

        let mut f = base_frame.clone();
        f[16..20].copy_from_slice(
            &(u32::try_from(COMPACT_MAX_UNCOMPRESSED_BYTES + 1).expect("cap fits u32"))
                .to_le_bytes(),
        );
        cases.push((
            "uncompressed-over-cap",
            f,
            D10Error::Corrupt("uncompressed length exceeds the 256 KiB cap"),
        ));

        let mut f = base_frame.clone();
        f[20..24].copy_from_slice(
            &(u32::try_from(COMPACT_MAX_COMPRESSED_BYTES + 1).expect("codec cap fits u32"))
                .to_le_bytes(),
        );
        cases.push((
            "compressed-over-cap",
            f,
            D10Error::Corrupt("compressed length exceeds the codec cap"),
        ));

        let mut f = base_frame.clone();
        f[56] ^= 1;
        cases.push((
            "header-digest",
            f,
            D10Error::Corrupt("block header digest mismatch"),
        ));

        let mut f = base_frame.clone();
        f[24] ^= 1;
        recompute_header_digest(&mut f, header_len);
        cases.push(("payload-sha256", f, D10Error::ChecksumMismatch));

        let mut f = base_frame.clone();
        f[compressed_start + 10] ^= 0xFF;
        cases.push((
            "compressed-payload-corrupt",
            f,
            D10Error::Corrupt("Zstd payload is corrupt"),
        ));

        let mut trailing = base_frame.clone();
        trailing.push(0);
        cases.push(("trailing-byte", trailing, D10Error::TrailingData));

        cases.push((
            "inline-replay-count",
            replay_tamper(&|payload| {
                payload[replay_start..replay_start + 2].copy_from_slice(&1u16.to_le_bytes());
            }),
            D10Error::Corrupt("inline replay count"),
        ));

        cases.push((
            "inline-replay-order",
            replay_tamper(&|payload| {
                let first = replay_start + 2;
                let second = first + replay_record_len;
                for offset in 0..replay_record_len {
                    payload.swap(first + offset, second + offset);
                }
            }),
            D10Error::Corrupt("inline replay keys are not strictly sorted"),
        ));

        cases.push((
            "inline-replay-entry-mismatch",
            replay_tamper(&|payload| {
                payload[replay_start + 2] = 1;
            }),
            D10Error::Corrupt("inline replay entry differs from metadata"),
        ));

        cases.push((
            "inline-replay-ordinal-out-of-range",
            replay_tamper(&|payload| {
                payload[replay_start + 2] = 2;
            }),
            D10Error::Corrupt("inline replay ordinal"),
        ));

        // Inline replay completeness is enforced by replay_count == record_count,
        // the in-range unique-ordinal check, and strict key sorting; together they
        // imply every metadata record is indexed. The replay-count and ordinal
        // cases below cover those boundary checks.
        cases.push((
            "inline-replay-duplicate-ordinal",
            replay_tamper(&|payload| {
                payload[replay_start + 2 + replay_record_len] = payload[replay_start + 2];
            }),
            D10Error::Corrupt("inline replay ordinal"),
        ));

        let mut f = base_frame.clone();
        f[compressed_start..compressed_start + 4].copy_from_slice(&[0, 0, 0, 0]);
        cases.push((
            "zstd-invalid-magic",
            f,
            D10Error::Corrupt("invalid Zstd magic"),
        ));

        let mut f = base_frame.clone();
        f[compressed_start..compressed_start + 4].copy_from_slice(&LEGACY_ZSTD_MAGICS[0]);
        cases.push((
            "zstd-legacy-frame",
            f,
            D10Error::Corrupt("legacy Zstd frame is unsupported"),
        ));

        let mut f = base_frame.clone();
        f[compressed_start + 4] |= 0x08;
        cases.push((
            "zstd-reserved-descriptor",
            f,
            D10Error::Corrupt("reserved Zstd descriptor bit is set"),
        ));

        let mut f = base_frame.clone();
        f[compressed_start + 4] = 0;
        f[compressed_start + 5] = 0xFF;
        cases.push((
            "zstd-window-over-cap",
            f,
            D10Error::Corrupt("Zstd window exceeds 256 KiB"),
        ));

        cases.push((
            "zstd-expansion-over-declared",
            rebuild_frame_payload(
                &auth,
                1,
                &base_frame,
                &base_payload,
                Some(base_payload.len() - 1),
            ),
            D10Error::Corrupt("Zstd expansion exceeds declared length"),
        ));

        cases.push((
            "zstd-output-shorter-than-declared",
            rebuild_frame_payload(
                &auth,
                1,
                &base_frame,
                &base_payload,
                Some(base_payload.len() + 1),
            ),
            D10Error::ChecksumMismatch,
        ));

        for (name, frame, expected) in &cases {
            assert_eq!(
                decode_compact_frame(&auth, 1, frame),
                Err(expected.clone()),
                "decode tamper case {name}"
            );
            let mut tampered = base_block.clone();
            tampered.frame = frame.clone();
            assert_eq!(
                write_compact_blocks(
                    &mut store.connection,
                    Arm::InlineReplayTimeIndex,
                    &handle,
                    &[tampered],
                ),
                Err(expected.clone()),
                "write tamper case {name}"
            );
            let blocks: i64 = store
                .connection
                .query_row("SELECT COUNT(*) FROM d10_compact_blocks", [], |row| {
                    row.get(0)
                })
                .expect("count blocks after tamper");
            assert_eq!(blocks, 0, "tamper case {name} inserted a block");
            let time_rows: i64 = store
                .connection
                .query_row("SELECT COUNT(*) FROM d10_time_index", [], |row| row.get(0))
                .expect("count time rows after tamper");
            assert_eq!(time_rows, 0, "tamper case {name} inserted a time row");
        }

        assert_eq!(
            zstd_decompress_bounded(&[0u8; 4], 1),
            Err(D10Error::Corrupt("Zstd header is truncated"))
        );
        let mut content_over = ZSTD_MAGIC.to_vec();
        content_over.push(0xA0);
        content_over.extend_from_slice(
            &(u32::try_from(COMPACT_MAX_ZSTD_WINDOW_BYTES + 1).expect("window cap fits u32"))
                .to_le_bytes(),
        );
        content_over.extend_from_slice(&[0u8; 4]);
        assert_eq!(
            zstd_decompress_bounded(&content_over, 1),
            Err(D10Error::Corrupt("Zstd content size exceeds 256 KiB"))
        );

        let report = write_compact_blocks(
            &mut store.connection,
            Arm::InlineReplayTimeIndex,
            &handle,
            &[base_block],
        )
        .expect("write valid baseline after malformed controls");
        assert_eq!(report.inserted_blocks, 1);
        assert_eq!(report.inserted_records, 2);
        let summary = validate_arm(&store.connection, Arm::InlineReplayTimeIndex)
            .expect("validate baseline after malformed controls");
        assert_eq!(summary.blocks, 1);
        assert_eq!(summary.records, 2);
    }
}
