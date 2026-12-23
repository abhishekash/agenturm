//! Source-, session-, and access-domain-scoped storage for compressed evidence.
//!
//! The schema fragment is deliberately separate from the compact candidate's
//! exact object inventory. The validated private-store owner must compose this
//! fragment and call these helpers only after its existing writer-lease and
//! access checks; this module never opens a path or creates a sidecar.

#![allow(dead_code)]

use crate::evidence_codec::{self, CodecError, DecodedBlock, HEADER_BYTES, MAX_BLOCK_FRAME_BYTES};
use agenturm_sqlite_metrics::StatementVmBudget;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};

pub(crate) const MAX_SOURCE_ID_BYTES: usize = 96;
pub(crate) const MAX_SESSION_ID_BYTES: usize = 512;
pub(crate) const MAX_ACCESS_DOMAIN_BYTES: usize = 128;
pub(crate) const MAX_ARCHIVE_INPUT_RECORDS: usize = 4096;
pub(crate) const MAX_LOOKUP_BLOCKS: usize = 8;
const INTEGRITY_BLOCK_PAGE_SIZE: i64 = 64;

/// Schema fragment for block storage in the same private SQLite database.
///
/// The surrounding candidate schema owner is responsible for adding this
/// fragment to its exact schema contract before these APIs are made available.
pub(crate) const SCHEMA_FRAGMENT: &str = r#"
CREATE TABLE agenturm_evidence_blocks (
    block_id INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id TEXT NOT NULL
        CHECK (length(CAST(source_id AS BLOB)) BETWEEN 1 AND 96),
    session_id TEXT
        CHECK (session_id IS NULL OR length(CAST(session_id AS BLOB)) BETWEEN 1 AND 512),
    access_domain TEXT NOT NULL
        CHECK (length(CAST(access_domain AS BLOB)) BETWEEN 1 AND 128),
    frame_version INTEGER NOT NULL CHECK (frame_version = 1),
    codec_id INTEGER NOT NULL CHECK (codec_id = 1),
    checksum BLOB NOT NULL
        CHECK (typeof(checksum) = 'blob' AND length(checksum) = 32),
    header_digest BLOB NOT NULL
        CHECK (typeof(header_digest) = 'blob' AND length(header_digest) = 32),
    record_count INTEGER NOT NULL CHECK (record_count BETWEEN 1 AND 128),
    uncompressed_len INTEGER NOT NULL CHECK (uncompressed_len BETWEEN 1 AND 262144),
    compressed_len INTEGER NOT NULL CHECK (compressed_len BETWEEN 1 AND 524288),
    first_observed_at_unix_ns INTEGER NOT NULL
        CHECK (first_observed_at_unix_ns >= 0),
    last_observed_at_unix_ns INTEGER NOT NULL
        CHECK (last_observed_at_unix_ns >= first_observed_at_unix_ns),
    archived_at_unix_ns INTEGER NOT NULL CHECK (archived_at_unix_ns >= 0),
    frame BLOB NOT NULL
        CHECK (typeof(frame) = 'blob' AND length(frame) BETWEEN 57 AND 524344),
    CHECK (length(frame) = 56 + compressed_len)
);

CREATE INDEX agenturm_evidence_blocks_by_owner
    ON agenturm_evidence_blocks (source_id, session_id, access_domain, block_id);
"#;

/// Exact identity boundary for an archived evidence block.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct EvidenceOwner {
    source_id: String,
    session_id: Option<String>,
    access_domain: String,
}

impl EvidenceOwner {
    pub fn new(
        source_id: impl Into<String>,
        session_id: Option<String>,
        access_domain: impl Into<String>,
    ) -> Result<Self, EvidenceBlockError> {
        let owner = Self {
            source_id: source_id.into(),
            session_id,
            access_domain: access_domain.into(),
        };
        owner.validate()?;
        Ok(owner)
    }

    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    #[allow(dead_code)]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn access_domain(&self) -> &str {
        &self.access_domain
    }

    fn validate(&self) -> Result<(), EvidenceBlockError> {
        validate_owner_text("source_id", &self.source_id, MAX_SOURCE_ID_BYTES)?;
        if let Some(session_id) = &self.session_id {
            validate_owner_text("session_id", session_id, MAX_SESSION_ID_BYTES)?;
        }
        validate_owner_text(
            "access_domain",
            &self.access_domain,
            MAX_ACCESS_DOMAIN_BYTES,
        )
    }
}

fn validate_owner_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), EvidenceBlockError> {
    if value.is_empty() || value.len() > max_bytes || value.contains('\0') {
        return Err(EvidenceBlockError::InvalidOwner(field));
    }
    Ok(())
}

/// One source observation proposed for archival.
#[derive(Clone, Eq, PartialEq)]
pub struct EvidenceRecord {
    pub owner: EvidenceOwner,
    pub observed_at_unix_ns: u64,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for EvidenceRecord {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EvidenceRecord")
            .field("owner", &self.owner)
            .field("observed_at_unix_ns", &self.observed_at_unix_ns)
            .field("bytes_len", &self.bytes.len())
            .field("bytes", &"[REDACTED]")
            .finish()
    }
}

impl EvidenceRecord {
    pub fn new(owner: EvidenceOwner, observed_at_unix_ns: u64, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            owner,
            observed_at_unix_ns,
            bytes: bytes.into(),
        }
    }
}

#[derive(Debug)]
pub enum EvidenceBlockError {
    EmptyBatch,
    InvalidOwner(&'static str),
    TimestampOutOfRange,
    TooManyInputRecords { count: usize, limit: usize },
    InvalidLookupLimit { limit: usize, max: usize },
    Codec(CodecError),
    Sqlite(rusqlite::Error),
    CorruptStoredBlock(&'static str),
    StatementBudgetExceeded,
}

impl Display for EvidenceBlockError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBatch => formatter.write_str("evidence archive batch is empty"),
            Self::InvalidOwner(field) => write!(formatter, "invalid evidence owner {field}"),
            Self::TimestampOutOfRange => {
                formatter.write_str("evidence timestamp exceeds SQLite's signed range")
            }
            Self::TooManyInputRecords { count, limit } => {
                write!(
                    formatter,
                    "evidence batch has {count} records; limit is {limit}"
                )
            }
            Self::InvalidLookupLimit { limit, max } => {
                write!(
                    formatter,
                    "evidence lookup limit {limit} is outside 1..={max}"
                )
            }
            Self::Codec(error) => Display::fmt(error, formatter),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::CorruptStoredBlock(reason) => {
                write!(formatter, "stored evidence block is invalid: {reason}")
            }
            Self::StatementBudgetExceeded => {
                formatter.write_str("evidence block read exceeded its statement VM budget")
            }
        }
    }
}

impl std::error::Error for EvidenceBlockError {}

impl From<CodecError> for EvidenceBlockError {
    fn from(error: CodecError) -> Self {
        Self::Codec(error)
    }
}

impl From<rusqlite::Error> for EvidenceBlockError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

fn stop_if_statement_budget_exceeded(
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<(), EvidenceBlockError> {
    if budget.is_some_and(|budget| budget.exceeded()) {
        Err(EvidenceBlockError::StatementBudgetExceeded)
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OversizedEvidenceRecord {
    pub input_index: usize,
    pub owner: EvidenceOwner,
    pub bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvidenceArchiveReport {
    pub stored_blocks: usize,
    pub archived_records: usize,
    /// Valid observations larger than the codec's record bound remain on the
    /// caller's hot path and are reported by original input position.
    pub oversized: Vec<OversizedEvidenceRecord>,
}

/// Exact mapping captured while D02 input records are assigned to encoded
/// block slots. D04 uses these assignments directly instead of reconstructing
/// slot numbers from a later scan or sort.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EvidenceArchiveAssignment {
    pub(crate) input_index: usize,
    pub(crate) block_id: i64,
    pub(crate) slot: usize,
}

#[derive(Debug)]
pub(crate) struct EvidenceArchiveWithAssignments {
    pub(crate) report: EvidenceArchiveReport,
    pub(crate) assignments: Vec<EvidenceArchiveAssignment>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct StoredEvidenceBlock {
    pub block_id: i64,
    pub owner: EvidenceOwner,
    pub frame_version: u8,
    pub codec_id: u8,
    pub checksum: [u8; 32],
    pub record_count: usize,
    pub uncompressed_len: usize,
    pub compressed_len: usize,
    pub first_observed_at_unix_ns: u64,
    pub last_observed_at_unix_ns: u64,
    pub archived_at_unix_ns: u64,
    /// Actual complete encoded BLOB length, including the frame header.
    pub stored_frame_bytes: usize,
    pub records: Vec<Vec<u8>>,
}

impl fmt::Debug for StoredEvidenceBlock {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredEvidenceBlock")
            .field("block_id", &self.block_id)
            .field("owner", &self.owner)
            .field("frame_version", &self.frame_version)
            .field("codec_id", &self.codec_id)
            .field("checksum", &self.checksum)
            .field("record_count", &self.record_count)
            .field("uncompressed_len", &self.uncompressed_len)
            .field("compressed_len", &self.compressed_len)
            .field("first_observed_at_unix_ns", &self.first_observed_at_unix_ns)
            .field("last_observed_at_unix_ns", &self.last_observed_at_unix_ns)
            .field("archived_at_unix_ns", &self.archived_at_unix_ns)
            .field("stored_frame_bytes", &self.stored_frame_bytes)
            .field("records", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvidenceSizeAccounting {
    pub block_count: u64,
    pub record_count: u64,
    pub uncompressed_bytes: u64,
    /// Sum of SQLite `length(frame)`, not a value inferred from metadata.
    pub actual_stored_bytes: u64,
}

struct PendingBlock {
    owner: EvidenceOwner,
    frame: Vec<u8>,
    frame_version: u8,
    codec_id: u8,
    checksum: [u8; 32],
    header_digest: [u8; 32],
    record_count: usize,
    input_indices: Vec<usize>,
    uncompressed_len: usize,
    compressed_len: usize,
    first_observed_at_unix_ns: u64,
    last_observed_at_unix_ns: u64,
}

/// Fully validated and encoded archive data, prepared without a SQLite
/// transaction. The exact original input indices are retained until insertion
/// assigns block IDs, so callers can safely prepare outside writer ownership
/// and then atomically insert blocks and update their locators.
pub(crate) struct PreparedEvidenceArchive {
    pending: Vec<PendingBlock>,
    oversized: Vec<OversizedEvidenceRecord>,
    archived_records: usize,
    input_count: usize,
    archived_at_unix_ns: i64,
}

/// Validates and encodes records without reading or writing SQLite.
///
/// Every block remains within one exact
/// `(source_id, session_id, access_domain)` owner group. This operation is
/// suitable for running between a bounded read selection and a later
/// `BEGIN IMMEDIATE` transaction.
pub(crate) fn prepare_evidence_records(
    records: &[EvidenceRecord],
    archived_at_unix_ns: u64,
) -> Result<PreparedEvidenceArchive, EvidenceBlockError> {
    if records.is_empty() {
        return Err(EvidenceBlockError::EmptyBatch);
    }
    if records.len() > MAX_ARCHIVE_INPUT_RECORDS {
        return Err(EvidenceBlockError::TooManyInputRecords {
            count: records.len(),
            limit: MAX_ARCHIVE_INPUT_RECORDS,
        });
    }
    let archived_at = sqlite_time(archived_at_unix_ns)?;

    let mut groups: BTreeMap<EvidenceOwner, Vec<(usize, &EvidenceRecord)>> = BTreeMap::new();
    for (input_index, record) in records.iter().enumerate() {
        record.owner.validate()?;
        sqlite_time(record.observed_at_unix_ns)?;
        groups
            .entry(record.owner.clone())
            .or_default()
            .push((input_index, record));
    }

    // Validate and encode every group before writing to the caller's
    // transaction. This prevents a codec/input error from leaving partial rows
    // in the transaction.
    let mut pending = Vec::new();
    let mut oversized = Vec::new();
    let mut archived_records = 0usize;
    for (owner, group) in groups {
        let input: Vec<&[u8]> = group
            .iter()
            .map(|(_, record)| record.bytes.as_slice())
            .collect();
        let encoded = evidence_codec::encode_batch(&input)?;
        let mut oversized_indices = Vec::with_capacity(encoded.oversized.len());
        for item in encoded.oversized {
            let (input_index, record) = group[item.index];
            oversized_indices.push(item.index);
            oversized.push(OversizedEvidenceRecord {
                input_index,
                owner: owner.clone(),
                bytes: record.bytes.len(),
            });
        }
        let eligible: Vec<(usize, &EvidenceRecord)> = group
            .iter()
            .enumerate()
            .filter(|(index, _)| !oversized_indices.contains(index))
            .map(|(_, (input_index, record))| (*input_index, *record))
            .collect();

        let mut offset = 0usize;
        for frame in encoded.blocks {
            let decoded = evidence_codec::decode_block(&frame)?;
            let end = offset.checked_add(decoded.record_count).ok_or(
                EvidenceBlockError::CorruptStoredBlock("encoded record count overflow"),
            )?;
            let block_records =
                eligible
                    .get(offset..end)
                    .ok_or(EvidenceBlockError::CorruptStoredBlock(
                        "encoded records do not match owner group",
                    ))?;
            let first_observed_at_unix_ns = block_records
                .iter()
                .map(|(_, record)| record.observed_at_unix_ns)
                .min()
                .ok_or(EvidenceBlockError::CorruptStoredBlock(
                    "encoded block has no observations",
                ))?;
            let last_observed_at_unix_ns = block_records
                .iter()
                .map(|(_, record)| record.observed_at_unix_ns)
                .max()
                .ok_or(EvidenceBlockError::CorruptStoredBlock(
                    "encoded block has no observations",
                ))?;
            if decoded.records.len() != block_records.len()
                || decoded
                    .records
                    .iter()
                    .zip(block_records)
                    .any(|(encoded, (_, original))| encoded != &original.bytes)
            {
                return Err(EvidenceBlockError::CorruptStoredBlock(
                    "codec output changed record order or bytes",
                ));
            }
            let header_digest = evidence_header_digest(
                &owner,
                first_observed_at_unix_ns,
                last_observed_at_unix_ns,
                &frame,
            );
            archived_records += decoded.record_count;
            pending.push(PendingBlock {
                owner: owner.clone(),
                frame,
                // Retain decoded record payloads only while checking this block.
                // Pending blocks keep the encoded frame and compact metadata for
                // atomic insertion, bounding decoded memory to one codec block.
                frame_version: decoded.frame_version,
                codec_id: decoded.codec_id,
                checksum: decoded.checksum,
                header_digest,
                record_count: decoded.record_count,
                input_indices: block_records
                    .iter()
                    .map(|(input_index, _)| *input_index)
                    .collect(),
                uncompressed_len: decoded.uncompressed_len,
                compressed_len: decoded.compressed_len,
                first_observed_at_unix_ns,
                last_observed_at_unix_ns,
            });
            offset = end;
        }
        if offset != eligible.len() || encoded.archived_record_count != eligible.len() {
            return Err(EvidenceBlockError::CorruptStoredBlock(
                "encoded block count does not cover owner group",
            ));
        }
    }

    Ok(PreparedEvidenceArchive {
        pending,
        oversized,
        archived_records,
        input_count: records.len(),
        archived_at_unix_ns: archived_at,
    })
}

/// Inserts a previously prepared archive in the caller's transaction and
/// returns the exact block/slot assignment for each archived original input.
/// This performs no compression or other encoding while holding the writer
/// transaction.
pub(crate) fn insert_prepared_evidence_records_in(
    transaction: &Transaction<'_>,
    prepared: PreparedEvidenceArchive,
) -> Result<EvidenceArchiveWithAssignments, EvidenceBlockError> {
    let mut assignments = Vec::with_capacity(prepared.archived_records);
    {
        let mut insert = transaction.prepare_cached(
            "INSERT INTO agenturm_evidence_blocks
                 (source_id, session_id, access_domain, frame_version, codec_id,
                  checksum, header_digest, record_count, uncompressed_len, compressed_len,
                  first_observed_at_unix_ns, last_observed_at_unix_ns,
                  archived_at_unix_ns, frame)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )?;
        for block in &prepared.pending {
            insert.execute(params![
                block.owner.source_id,
                block.owner.session_id,
                block.owner.access_domain,
                i64::from(block.frame_version),
                i64::from(block.codec_id),
                block.checksum.as_slice(),
                block.header_digest.as_slice(),
                i64::try_from(block.record_count)
                    .map_err(|_| EvidenceBlockError::CorruptStoredBlock("record count overflow"))?,
                i64::try_from(block.uncompressed_len)
                    .map_err(|_| EvidenceBlockError::CorruptStoredBlock("length overflow"))?,
                i64::try_from(block.compressed_len)
                    .map_err(|_| EvidenceBlockError::CorruptStoredBlock("length overflow"))?,
                sqlite_time(block.first_observed_at_unix_ns)?,
                sqlite_time(block.last_observed_at_unix_ns)?,
                prepared.archived_at_unix_ns,
                block.frame,
            ])?;
            let block_id = transaction.last_insert_rowid();
            assignments.extend(block.input_indices.iter().copied().enumerate().map(
                |(slot, input_index)| EvidenceArchiveAssignment {
                    input_index,
                    block_id,
                    slot,
                },
            ));
        }
    }

    if assignments.len() != prepared.archived_records
        || assignments
            .iter()
            .any(|assignment| assignment.input_index >= prepared.input_count)
    {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "archive assignments do not match encoded record count",
        ));
    }

    Ok(EvidenceArchiveWithAssignments {
        report: EvidenceArchiveReport {
            stored_blocks: prepared.pending.len(),
            archived_records: prepared.archived_records,
            oversized: prepared.oversized.clone(),
        },
        assignments,
    })
}

/// Encodes and stores records within the caller's transaction, preserving the
/// existing API behavior and exact input assignments. New background callers
/// should call [`prepare_evidence_records`] before opening their writer
/// transaction, then [`insert_prepared_evidence_records_in`] inside it.
pub(crate) fn archive_evidence_records_in(
    transaction: &Transaction<'_>,
    records: &[EvidenceRecord],
    archived_at_unix_ns: u64,
) -> Result<EvidenceArchiveReport, EvidenceBlockError> {
    archive_evidence_records_with_assignments_in(transaction, records, archived_at_unix_ns)
        .map(|archived| archived.report)
}

/// Archives records and preserves each original input index through owner
/// grouping, oversized-record filtering, encoding, and block insertion.
pub(crate) fn archive_evidence_records_with_assignments_in(
    transaction: &Transaction<'_>,
    records: &[EvidenceRecord],
    archived_at_unix_ns: u64,
) -> Result<EvidenceArchiveWithAssignments, EvidenceBlockError> {
    let prepared = prepare_evidence_records(records, archived_at_unix_ns)?;
    insert_prepared_evidence_records_in(transaction, prepared)
}

struct StoredHeader {
    block_id: i64,
    owner: EvidenceOwner,
    frame_version: i64,
    codec_id: i64,
    checksum: Option<Vec<u8>>,
    header_digest: Option<Vec<u8>>,
    record_count: i64,
    uncompressed_len: i64,
    compressed_len: i64,
    first_observed_at_unix_ns: i64,
    last_observed_at_unix_ns: i64,
    archived_at_unix_ns: i64,
    frame_len: i64,
}

/// Reads at most eight newest blocks for one exact owner. The metadata scan
/// checks `length(frame)` before loading any BLOB, bounding the subsequent
/// allocation to the codec's complete-frame limit.
pub(crate) fn read_evidence_blocks_in(
    transaction: &Transaction<'_>,
    owner: &EvidenceOwner,
    limit: usize,
) -> Result<Vec<StoredEvidenceBlock>, EvidenceBlockError> {
    owner.validate()?;
    if !(1..=MAX_LOOKUP_BLOCKS).contains(&limit) {
        return Err(EvidenceBlockError::InvalidLookupLimit {
            limit,
            max: MAX_LOOKUP_BLOCKS,
        });
    }
    let headers = {
        let mut statement = transaction.prepare(
            "SELECT block_id, source_id, session_id, access_domain,
                    frame_version, codec_id,
                    CASE WHEN typeof(checksum) = 'blob' AND length(checksum) = 32
                         THEN checksum END,
                    CASE WHEN typeof(header_digest) = 'blob' AND length(header_digest) = 32
                         THEN header_digest END,
                    record_count,
                    uncompressed_len, compressed_len,
                    first_observed_at_unix_ns, last_observed_at_unix_ns,
                    archived_at_unix_ns, length(frame)
             FROM agenturm_evidence_blocks
             WHERE source_id = ?1 AND session_id IS ?2 AND access_domain = ?3
             ORDER BY block_id DESC
             LIMIT ?4",
        )?;
        statement
            .query_map(
                params![
                    owner.source_id,
                    owner.session_id,
                    owner.access_domain,
                    i64::try_from(limit).expect("lookup limit is small"),
                ],
                |row| {
                    Ok(StoredHeader {
                        block_id: row.get(0)?,
                        owner: EvidenceOwner {
                            source_id: row.get(1)?,
                            session_id: row.get(2)?,
                            access_domain: row.get(3)?,
                        },
                        frame_version: row.get(4)?,
                        codec_id: row.get(5)?,
                        checksum: row.get(6)?,
                        header_digest: row.get(7)?,
                        record_count: row.get(8)?,
                        uncompressed_len: row.get(9)?,
                        compressed_len: row.get(10)?,
                        first_observed_at_unix_ns: row.get(11)?,
                        last_observed_at_unix_ns: row.get(12)?,
                        archived_at_unix_ns: row.get(13)?,
                        frame_len: row.get(14)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut blocks = Vec::with_capacity(headers.len());
    for header in headers {
        if header.owner != *owner {
            return Err(EvidenceBlockError::CorruptStoredBlock(
                "row escaped exact ownership query",
            ));
        }
        let frame_len = admitted_frame_len(header.frame_len).ok_or(
            EvidenceBlockError::CorruptStoredBlock("frame BLOB length exceeds codec bounds"),
        )?;
        let frame: Vec<u8> = transaction
            .query_row(
                "SELECT frame FROM agenturm_evidence_blocks WHERE block_id = ?1",
                [header.block_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(EvidenceBlockError::CorruptStoredBlock(
                "selected block disappeared",
            ))?;
        if frame.len() != frame_len {
            return Err(EvidenceBlockError::CorruptStoredBlock(
                "frame length changed during lookup",
            ));
        }
        let decoded = evidence_codec::decode_block(&frame)?;
        validate_header(&header, &decoded, &frame)?;
        blocks.push(StoredEvidenceBlock {
            block_id: header.block_id,
            owner: header.owner,
            frame_version: decoded.frame_version,
            codec_id: decoded.codec_id,
            checksum: decoded.checksum,
            record_count: decoded.record_count,
            uncompressed_len: decoded.uncompressed_len,
            compressed_len: decoded.compressed_len,
            first_observed_at_unix_ns: nonnegative_time(header.first_observed_at_unix_ns)?,
            last_observed_at_unix_ns: nonnegative_time(header.last_observed_at_unix_ns)?,
            archived_at_unix_ns: nonnegative_time(header.archived_at_unix_ns)?,
            stored_frame_bytes: frame.len(),
            records: decoded.records,
        });
    }
    blocks.reverse();
    Ok(blocks)
}

/// Scans every stored block in bounded pages, decoding one frame at a time
/// and verifying its row metadata and header digest. Keyset pagination keeps
/// statement work and memory bounded by the page and codec frame limits.
pub(crate) fn validate_all_blocks_in(
    transaction: &Transaction<'_>,
) -> Result<(), EvidenceBlockError> {
    let mut after_block_id: Option<i64> = None;
    loop {
        let headers = {
            let mut statement = transaction.prepare(
                "SELECT block_id, source_id, session_id, access_domain,
                        frame_version, codec_id,
                        CASE WHEN typeof(checksum) = 'blob' AND length(checksum) = 32
                             THEN checksum END,
                        CASE WHEN typeof(header_digest) = 'blob' AND length(header_digest) = 32
                             THEN header_digest END,
                        record_count,
                        uncompressed_len, compressed_len,
                        first_observed_at_unix_ns, last_observed_at_unix_ns,
                        archived_at_unix_ns, length(frame)
                 FROM agenturm_evidence_blocks
                 WHERE (?1 IS NULL OR block_id > ?1)
                 ORDER BY block_id
                 LIMIT ?2",
            )?;
            statement
                .query_map(params![after_block_id, INTEGRITY_BLOCK_PAGE_SIZE], |row| {
                    Ok(StoredHeader {
                        block_id: row.get(0)?,
                        owner: EvidenceOwner {
                            source_id: row.get(1)?,
                            session_id: row.get(2)?,
                            access_domain: row.get(3)?,
                        },
                        frame_version: row.get(4)?,
                        codec_id: row.get(5)?,
                        checksum: row.get(6)?,
                        header_digest: row.get(7)?,
                        record_count: row.get(8)?,
                        uncompressed_len: row.get(9)?,
                        compressed_len: row.get(10)?,
                        first_observed_at_unix_ns: row.get(11)?,
                        last_observed_at_unix_ns: row.get(12)?,
                        archived_at_unix_ns: row.get(13)?,
                        frame_len: row.get(14)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        if headers.is_empty() {
            return Ok(());
        }
        let page_len = headers.len();
        for header in headers {
            header.owner.validate()?;
            let frame_len = admitted_frame_len(header.frame_len).ok_or(
                EvidenceBlockError::CorruptStoredBlock("frame BLOB length exceeds codec bounds"),
            )?;
            let frame: Vec<u8> = transaction
                .query_row(
                    "SELECT frame FROM agenturm_evidence_blocks WHERE block_id = ?1",
                    [header.block_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(EvidenceBlockError::CorruptStoredBlock(
                    "selected block disappeared",
                ))?;
            if frame.len() != frame_len {
                return Err(EvidenceBlockError::CorruptStoredBlock(
                    "frame length changed during integrity scan",
                ));
            }
            let decoded = evidence_codec::decode_block(&frame)?;
            validate_header(&header, &decoded, &frame)?;
            after_block_id = Some(header.block_id);
        }
        if page_len < INTEGRITY_BLOCK_PAGE_SIZE as usize {
            return Ok(());
        }
    }
}

/// Reads one exact block ID after checking its metadata owner and BLOB length.
/// The caller supplies the authorized owner; owner mismatch is rejected before
/// the frame BLOB is loaded or decompressed.
pub(crate) fn read_evidence_block_by_id_in(
    transaction: &Transaction<'_>,
    expected_owner: &EvidenceOwner,
    block_id: i64,
) -> Result<StoredEvidenceBlock, EvidenceBlockError> {
    read_evidence_block_by_id_with_budget_in(transaction, expected_owner, block_id, None)
}

pub(crate) fn read_evidence_block_by_id_v5_in(
    transaction: &Transaction<'_>,
    expected_owner: &EvidenceOwner,
    block_id: i64,
    budget: StatementVmBudget<'_, '_>,
) -> Result<StoredEvidenceBlock, EvidenceBlockError> {
    read_evidence_block_by_id_with_budget_in(transaction, expected_owner, block_id, Some(budget))
}

fn read_evidence_block_by_id_with_budget_in(
    transaction: &Transaction<'_>,
    expected_owner: &EvidenceOwner,
    block_id: i64,
    budget: Option<StatementVmBudget<'_, '_>>,
) -> Result<StoredEvidenceBlock, EvidenceBlockError> {
    expected_owner.validate()?;
    if block_id <= 0 {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "block ID is not positive",
        ));
    }

    let header = transaction
        .query_row(
            "SELECT block_id, source_id, session_id, access_domain,
                    frame_version, codec_id,
                    CASE WHEN typeof(checksum) = 'blob' AND length(checksum) = 32
                         THEN checksum END,
                    CASE WHEN typeof(header_digest) = 'blob' AND length(header_digest) = 32
                         THEN header_digest END,
                    record_count, uncompressed_len, compressed_len,
                    first_observed_at_unix_ns, last_observed_at_unix_ns,
                    archived_at_unix_ns, length(frame)
             FROM agenturm_evidence_blocks
             WHERE block_id = ?1",
            [block_id],
            |row| {
                Ok(StoredHeader {
                    block_id: row.get(0)?,
                    owner: EvidenceOwner {
                        source_id: row.get(1)?,
                        session_id: row.get(2)?,
                        access_domain: row.get(3)?,
                    },
                    frame_version: row.get(4)?,
                    codec_id: row.get(5)?,
                    checksum: row.get(6)?,
                    header_digest: row.get(7)?,
                    record_count: row.get(8)?,
                    uncompressed_len: row.get(9)?,
                    compressed_len: row.get(10)?,
                    first_observed_at_unix_ns: row.get(11)?,
                    last_observed_at_unix_ns: row.get(12)?,
                    archived_at_unix_ns: row.get(13)?,
                    frame_len: row.get(14)?,
                })
            },
        )
        .optional()?;
    stop_if_statement_budget_exceeded(budget)?;
    let header = header.ok_or(EvidenceBlockError::CorruptStoredBlock(
        "referenced block is missing",
    ))?;
    if header.owner != *expected_owner {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "referenced block owner does not match exact authorization scope",
        ));
    }
    let frame_len = admitted_frame_len(header.frame_len).ok_or(
        EvidenceBlockError::CorruptStoredBlock("frame BLOB length exceeds codec bounds"),
    )?;
    let frame: Vec<u8> = transaction.query_row(
        "SELECT frame FROM agenturm_evidence_blocks WHERE block_id = ?1",
        [block_id],
        |row| row.get(0),
    )?;
    stop_if_statement_budget_exceeded(budget)?;
    if frame.len() != frame_len {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "frame length changed during lookup",
        ));
    }
    let decoded = evidence_codec::decode_block(&frame)?;
    validate_header(&header, &decoded, &frame)?;
    Ok(StoredEvidenceBlock {
        block_id: header.block_id,
        owner: header.owner,
        frame_version: decoded.frame_version,
        codec_id: decoded.codec_id,
        checksum: decoded.checksum,
        record_count: decoded.record_count,
        uncompressed_len: decoded.uncompressed_len,
        compressed_len: decoded.compressed_len,
        first_observed_at_unix_ns: nonnegative_time(header.first_observed_at_unix_ns)?,
        last_observed_at_unix_ns: nonnegative_time(header.last_observed_at_unix_ns)?,
        archived_at_unix_ns: nonnegative_time(header.archived_at_unix_ns)?,
        stored_frame_bytes: frame.len(),
        records: decoded.records,
    })
}

fn admitted_frame_len(frame_len: i64) -> Option<usize> {
    if !(HEADER_BYTES as i64..=MAX_BLOCK_FRAME_BYTES as i64).contains(&frame_len) {
        return None;
    }
    usize::try_from(frame_len).ok()
}

fn validate_header(
    header: &StoredHeader,
    decoded: &DecodedBlock,
    frame: &[u8],
) -> Result<(), EvidenceBlockError> {
    if header.frame_version != i64::from(decoded.frame_version)
        || header.codec_id != i64::from(decoded.codec_id)
        || header.checksum.as_deref() != Some(decoded.checksum.as_slice())
        || header.record_count != decoded.record_count as i64
        || header.uncompressed_len != decoded.uncompressed_len as i64
        || header.compressed_len != decoded.compressed_len as i64
        || frame.len() != HEADER_BYTES + decoded.compressed_len
    {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite header does not match verified frame",
        ));
    }
    let expected_header_digest = evidence_header_digest(
        &header.owner,
        header.first_observed_at_unix_ns as u64,
        header.last_observed_at_unix_ns as u64,
        frame,
    );
    if header.header_digest.as_deref() != Some(expected_header_digest.as_slice()) {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "SQLite metadata digest does not match owner, time range, and frame",
        ));
    }
    let first = nonnegative_time(header.first_observed_at_unix_ns)?;
    let last = nonnegative_time(header.last_observed_at_unix_ns)?;
    nonnegative_time(header.archived_at_unix_ns)?;
    if first > last {
        return Err(EvidenceBlockError::CorruptStoredBlock(
            "observation time range is inverted",
        ));
    }
    Ok(())
}

/// Binds D02 row ownership and observation bounds to the exact D01 frame
/// without changing the D01 frame format.
fn evidence_header_digest(
    owner: &EvidenceOwner,
    first_observed_at_unix_ns: u64,
    last_observed_at_unix_ns: u64,
    frame: &[u8],
) -> [u8; 32] {
    fn update_field(hasher: &mut Sha256, value: &[u8]) {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value);
    }

    let mut hasher = Sha256::new();
    hasher.update(b"agenturm-v2-d02-evidence-header\0");
    update_field(&mut hasher, owner.source_id.as_bytes());
    match owner.session_id.as_deref() {
        Some(session_id) => {
            hasher.update([1]);
            update_field(&mut hasher, session_id.as_bytes());
        }
        None => hasher.update([0]),
    }
    update_field(&mut hasher, owner.access_domain.as_bytes());
    hasher.update(first_observed_at_unix_ns.to_le_bytes());
    hasher.update(last_observed_at_unix_ns.to_le_bytes());
    update_field(&mut hasher, frame);
    hasher.finalize().into()
}

/// Computes actual stored size with SQLite's BLOB lengths for one exact owner.
/// The aggregate uses constant result memory and never reads the BLOB payloads.
pub(crate) fn evidence_size_accounting(
    connection: &Connection,
    owner: &EvidenceOwner,
) -> Result<EvidenceSizeAccounting, EvidenceBlockError> {
    owner.validate()?;
    let (block_count, record_count, uncompressed_bytes, actual_stored_bytes): (i64, i64, i64, i64) =
        connection.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(record_count), 0),
                    COALESCE(SUM(uncompressed_len), 0),
                    COALESCE(SUM(length(frame)), 0)
             FROM agenturm_evidence_blocks
             WHERE source_id = ?1 AND session_id IS ?2 AND access_domain = ?3",
            params![owner.source_id, owner.session_id, owner.access_domain],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    Ok(EvidenceSizeAccounting {
        block_count: u64::try_from(block_count)
            .map_err(|_| EvidenceBlockError::CorruptStoredBlock("negative block count"))?,
        record_count: u64::try_from(record_count)
            .map_err(|_| EvidenceBlockError::CorruptStoredBlock("negative record count"))?,
        uncompressed_bytes: u64::try_from(uncompressed_bytes)
            .map_err(|_| EvidenceBlockError::CorruptStoredBlock("negative byte count"))?,
        actual_stored_bytes: u64::try_from(actual_stored_bytes)
            .map_err(|_| EvidenceBlockError::CorruptStoredBlock("negative stored byte count"))?,
    })
}

fn sqlite_time(value: u64) -> Result<i64, EvidenceBlockError> {
    i64::try_from(value).map_err(|_| EvidenceBlockError::TimestampOutOfRange)
}

fn nonnegative_time(value: i64) -> Result<u64, EvidenceBlockError> {
    u64::try_from(value).map_err(|_| EvidenceBlockError::CorruptStoredBlock("negative timestamp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_d02_frame_length_admission_rejects_values_that_wrap_on_32_bit() {
        let wrapping_length = i64::from(u32::MAX) + HEADER_BYTES as i64 + 1;

        assert_eq!(wrapping_length as u32 as usize, HEADER_BYTES);
        assert_eq!(admitted_frame_len(wrapping_length), None);
        assert_eq!(admitted_frame_len(HEADER_BYTES as i64), Some(HEADER_BYTES));
        assert_eq!(
            admitted_frame_len(MAX_BLOCK_FRAME_BYTES as i64),
            Some(MAX_BLOCK_FRAME_BYTES)
        );
    }
}
