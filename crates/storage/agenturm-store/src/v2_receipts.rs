//! Compact batch references and SHA-256 digests for Storage V2 (C03).
//!
//! V2 receipts keep the external `request_id` primary key and lookup path,
//! while observations reference the exact unique history batch `sequence`
//! instead of repeating the request string. SHA-256 batch, event and retired
//! observation digests are stored as exact 32-byte BLOBs. Canonical legacy
//! 64-character lowercase hex digests convert losslessly to and from those
//! bytes, and malformed or noncanonical encodings fail closed.
//!
//! The module is self-contained over `rusqlite`, `sha2`, `serde` and the
//! standard library so the orchestrator can register it as a store submodule
//! and compose the schema fragment without changing existing V1 callers.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{self, Display, Formatter};

/// SQL fragment for the C03 V2 receipt, history batch, observation reference
/// and retired observation tables/indexes.
pub const SCHEMA_FRAGMENT: &str = include_str!("v2_receipts_schema.sql");
/// Exact byte length of a stored SHA-256 digest.
pub const SHA256_BYTES: usize = 32;
/// Exact character length of the canonical legacy lowercase hex encoding.
pub const SHA256_LEGACY_HEX_CHARS: usize = 64;

const HEX_NIBBLES: &[u8; 16] = b"0123456789abcdef";

/// Errors returned by V2 receipt, batch reference and digest operations.
#[derive(Debug)]
pub enum ReceiptError {
    DigestLength { expected: usize, actual: usize },
    MalformedDigestHex,
    InvalidHistorySequence(i64),
    InvalidEventCount(i64),
    InvalidTimestamp(i64),
    ReceiptConflict,
    EventConflict { event_id: String },
    MissingReceipt { request_id: String },
    DuplicateHistoryBatch { request_id: String },
    DuplicateHistorySequence(i64),
    MissingHistoryBatch { request_id: String },
    CorruptState(&'static str),
    InvalidBatch(&'static str),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
}

impl Display for ReceiptError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::DigestLength { expected, actual } => {
                write!(
                    formatter,
                    "SHA-256 digest must be {expected} bytes, got {actual}"
                )
            }
            Self::MalformedDigestHex => formatter.write_str(
                "legacy SHA-256 digest must be 64 canonical lowercase hexadecimal characters",
            ),
            Self::InvalidHistorySequence(value) => {
                write!(
                    formatter,
                    "history batch sequence must be positive: {value}"
                )
            }
            Self::InvalidEventCount(value) => {
                write!(
                    formatter,
                    "receipt event count must be non-negative: {value}"
                )
            }
            Self::InvalidTimestamp(value) => {
                write!(formatter, "timestamp must be non-negative: {value}")
            }
            Self::ReceiptConflict => {
                formatter.write_str("request ID was reused with a different batch digest or source")
            }
            Self::EventConflict { event_id } => {
                write!(
                    formatter,
                    "event ID was reused with different content: {event_id}"
                )
            }
            Self::MissingReceipt { request_id } => {
                write!(formatter, "history batch receipt is missing: {request_id}")
            }
            Self::DuplicateHistoryBatch { request_id } => {
                write!(
                    formatter,
                    "request already has a history batch: {request_id}"
                )
            }
            Self::DuplicateHistorySequence(value) => {
                write!(
                    formatter,
                    "history batch sequence is already in use: {value}"
                )
            }
            Self::MissingHistoryBatch { request_id } => {
                write!(formatter, "receipt has no history batch: {request_id}")
            }
            Self::CorruptState(message) => {
                write!(formatter, "corrupt V2 receipt state: {message}")
            }
            Self::InvalidBatch(message) => {
                write!(formatter, "invalid compact admission batch: {message}")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Serialization(error) => Display::fmt(error, formatter),
        }
    }
}

impl Error for ReceiptError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for ReceiptError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for ReceiptError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

/// SHA-256 digest stored as exact 32-byte BLOB bytes.
///
/// Ordering is raw byte ordering, which is also the canonical lowercase
/// 64-character hex string order used by legacy rows. Serialization uses that
/// canonical legacy hex string so JSON and legacy interop stay lossless.
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Sha256Digest([u8; SHA256_BYTES]);

impl Sha256Digest {
    pub const BYTE_LEN: usize = SHA256_BYTES;
    pub const LEGACY_HEX_LEN: usize = SHA256_LEGACY_HEX_CHARS;

    /// Copies an exact 32-byte digest; every other length is rejected.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ReceiptError> {
        if bytes.len() != SHA256_BYTES {
            return Err(ReceiptError::DigestLength {
                expected: SHA256_BYTES,
                actual: bytes.len(),
            });
        }
        let mut digest = [0u8; SHA256_BYTES];
        digest.copy_from_slice(bytes);
        Ok(Self(digest))
    }

    /// Wraps exact digest bytes without truncation or re-encoding.
    pub const fn from_array(bytes: [u8; SHA256_BYTES]) -> Self {
        Self(bytes)
    }

    /// Decodes a canonical legacy 64-character lowercase hex digest.
    ///
    /// Uppercase, whitespace, prefixes, wrong lengths and non-hex characters
    /// are malformed and rejected.
    pub fn from_legacy_hex(hex: &str) -> Result<Self, ReceiptError> {
        let encoded = hex.as_bytes();
        if encoded.len() != SHA256_LEGACY_HEX_CHARS {
            return Err(ReceiptError::MalformedDigestHex);
        }
        let mut digest = [0u8; SHA256_BYTES];
        for (index, pair) in encoded.as_chunks::<2>().0.iter().enumerate() {
            let high = decode_lower_hex(pair[0]).ok_or(ReceiptError::MalformedDigestHex)?;
            let low = decode_lower_hex(pair[1]).ok_or(ReceiptError::MalformedDigestHex)?;
            digest[index] = (high << 4) | low;
        }
        Ok(Self(digest))
    }

    pub fn as_bytes(&self) -> &[u8; SHA256_BYTES] {
        &self.0
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub const fn into_bytes(self) -> [u8; SHA256_BYTES] {
        self.0
    }

    /// Encodes exact bytes as the canonical 64-character lowercase legacy hex.
    pub fn to_legacy_hex(self) -> String {
        let mut encoded = String::with_capacity(SHA256_LEGACY_HEX_CHARS);
        for byte in self.0 {
            encoded.push(HEX_NIBBLES[usize::from(byte >> 4)] as char);
            encoded.push(HEX_NIBBLES[usize::from(byte & 0x0f)] as char);
        }
        encoded
    }

    /// Computes SHA-256 over the caller's canonical digest input bytes.
    pub fn sha256(canonical_input: &[u8]) -> Self {
        let bytes: [u8; SHA256_BYTES] = Sha256::digest(canonical_input).into();
        Self(bytes)
    }
}

fn decode_lower_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl TryFrom<&[u8]> for Sha256Digest {
    type Error = ReceiptError;

    fn try_from(value: &[u8]) -> Result<Self, Self::Error> {
        Self::from_bytes(value)
    }
}

impl Display for Sha256Digest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_legacy_hex())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("Sha256Digest")
            .field(&self.to_legacy_hex())
            .finish()
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_legacy_hex())
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DigestVisitor;

        impl serde::de::Visitor<'_> for DigestVisitor {
            type Value = Sha256Digest;

            fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                formatter.write_str("a canonical 64-character lowercase SHA-256 hexadecimal digest")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: DeError,
            {
                Sha256Digest::from_legacy_hex(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(DigestVisitor)
    }
}

impl ToSql for Sha256Digest {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Blob(self.as_slice())))
    }
}

impl FromSql for Sha256Digest {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Blob(bytes) if bytes.len() == SHA256_BYTES => {
                let mut digest = [0u8; SHA256_BYTES];
                digest.copy_from_slice(bytes);
                Ok(Self(digest))
            }
            ValueRef::Blob(bytes) => Err(FromSqlError::InvalidBlobSize {
                expected_size: SHA256_BYTES,
                blob_size: bytes.len(),
            }),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

/// Unique positive history batch sequence identity.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HistorySequence(i64);

impl HistorySequence {
    pub fn new(value: i64) -> Result<Self, ReceiptError> {
        if value <= 0 {
            return Err(ReceiptError::InvalidHistorySequence(value));
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl Display for HistorySequence {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, formatter)
    }
}

impl Serialize for HistorySequence {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i64(self.0)
    }
}

impl<'de> Deserialize<'de> for HistorySequence {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

impl ToSql for HistorySequence {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.0))
    }
}

impl FromSql for HistorySequence {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Integer(value) => {
                HistorySequence::new(value).map_err(|_| FromSqlError::OutOfRange(value))
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

/// Result of an idempotent receipt or retired observation write.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordOutcome {
    Inserted,
    Replay,
}

/// Result of a compact transactional batch admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionOutcome {
    Committed {
        sequence: HistorySequence,
        inserted: usize,
    },
    Replay {
        sequence: HistorySequence,
    },
}

impl AdmissionOutcome {
    pub const fn sequence(self) -> HistorySequence {
        match self {
            Self::Committed { sequence, .. } | Self::Replay { sequence } => sequence,
        }
    }

    pub const fn inserted(self) -> usize {
        match self {
            Self::Committed { inserted, .. } => inserted,
            Self::Replay { .. } => 0,
        }
    }

    pub const fn replayed(self) -> bool {
        matches!(self, Self::Replay { .. })
    }
}

/// Typed V2 ingestion receipt retaining external request lookup.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptRecord {
    pub request_id: String,
    pub source_id: String,
    pub batch_digest: Sha256Digest,
    pub event_count: i64,
}

impl ReceiptRecord {
    pub fn new(
        request_id: impl Into<String>,
        source_id: impl Into<String>,
        batch_digest: Sha256Digest,
        event_count: i64,
    ) -> Result<Self, ReceiptError> {
        if event_count < 0 {
            return Err(ReceiptError::InvalidEventCount(event_count));
        }
        Ok(Self {
            request_id: request_id.into(),
            source_id: source_id.into(),
            batch_digest,
            event_count,
        })
    }
}

/// Typed history batch reference mapping request identity to unique sequence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchRecord {
    pub sequence: HistorySequence,
    pub request_id: String,
    pub admitted_at_unix_ns: i64,
}

/// External request lookup resolved through an observation's sequence reference.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationReference {
    pub history_sequence: HistorySequence,
    pub request_id: String,
}

/// Storage V2 observation scope matching the shared persistence contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactScope {
    Source,
    Session,
}

impl CompactScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Session => "session",
        }
    }
}

/// One compact observation row referencing its exact history batch sequence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactObservation {
    pub event_id: String,
    pub revision: u32,
    pub event_digest: Sha256Digest,
    pub scope: CompactScope,
    pub session_id: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub observed_at_unix_ns: i64,
    pub kind_json: String,
}

/// Compact batch admission input preserving canonical batch digest identity.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactBatchAdmission {
    pub request_id: String,
    pub source_id: String,
    pub batch_digest: Sha256Digest,
    pub admitted_at_unix_ns: i64,
    pub observations: Vec<CompactObservation>,
}

#[derive(Serialize)]
struct BatchDigestInput<'a, T> {
    source_id: &'a str,
    expected_cursor: &'a Option<String>,
    next_cursor: &'a str,
    observations: &'a [T],
}

#[derive(Serialize)]
struct EventDigestInput<'a, T> {
    source_id: &'a str,
    observation: &'a T,
}

/// Computes SHA-256 over canonical input bytes without changing the algorithm.
pub fn sha256_digest(canonical_input: &[u8]) -> Sha256Digest {
    Sha256Digest::sha256(canonical_input)
}

/// Legacy-compatible 64-character lowercase hex for canonical input bytes.
pub fn legacy_hex_digest(canonical_input: &[u8]) -> String {
    sha256_digest(canonical_input).to_legacy_hex()
}

/// Encodes canonical batch digest input exactly like the legacy store:
/// observations are stably sorted by `(event_id, revision)` and serialized
/// with the `source_id`, `expected_cursor`, `next_cursor`, `observations`
/// field order.
pub fn batch_digest_input<T, F>(
    source_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: &[T],
    key: F,
) -> Result<Vec<u8>, ReceiptError>
where
    T: Serialize,
    F: for<'a> Fn(&'a T) -> (&'a str, u32),
{
    let mut sorted = observations.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| {
        let (left_id, left_revision) = key(left);
        let (right_id, right_revision) = key(right);
        left_id
            .cmp(right_id)
            .then(left_revision.cmp(&right_revision))
    });
    let expected_cursor = expected_cursor.map(str::to_owned);
    let encoded = serde_json::to_vec(&BatchDigestInput {
        source_id,
        expected_cursor: &expected_cursor,
        next_cursor,
        observations: &sorted,
    })?;
    Ok(encoded)
}

/// Computes the canonical batch digest as exact 32 BLOB bytes.
pub fn batch_digest<T, F>(
    source_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: &[T],
    key: F,
) -> Result<Sha256Digest, ReceiptError>
where
    T: Serialize,
    F: for<'a> Fn(&'a T) -> (&'a str, u32),
{
    let encoded = batch_digest_input(source_id, expected_cursor, next_cursor, observations, key)?;
    Ok(sha256_digest(&encoded))
}

/// Encodes canonical event digest input exactly like the legacy store.
pub fn event_digest_input<T: Serialize>(
    source_id: &str,
    observation: &T,
) -> Result<Vec<u8>, ReceiptError> {
    let encoded = serde_json::to_vec(&EventDigestInput {
        source_id,
        observation,
    })?;
    Ok(encoded)
}

/// Computes the canonical event digest as exact 32 BLOB bytes.
pub fn event_digest<T: Serialize>(
    source_id: &str,
    observation: &T,
) -> Result<Sha256Digest, ReceiptError> {
    let encoded = event_digest_input(source_id, observation)?;
    Ok(sha256_digest(&encoded))
}

/// Creates the C03 V2 receipt/digest schema fragment in a fresh database.
pub fn install_schema(connection: &Connection) -> Result<(), ReceiptError> {
    connection.execute_batch(SCHEMA_FRAGMENT)?;
    Ok(())
}

/// Looks up an external request receipt and validates its exact digest BLOB.
pub fn receipt_for_request(
    connection: &Connection,
    request_id: &str,
) -> Result<Option<ReceiptRecord>, ReceiptError> {
    let raw: Option<(String, String, Sha256Digest, i64)> = connection
        .query_row(
            "SELECT request_id, source_id, batch_digest, event_count
             FROM agenturm_ingest_receipts WHERE request_id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    raw.map(|(request_id, source_id, batch_digest, event_count)| {
        ReceiptRecord::new(request_id, source_id, batch_digest, event_count)
    })
    .transpose()
}

/// Records a receipt once. The same request and digest source is a zero-write
/// replay; a changed digest or source under the request conflicts.
pub fn record_receipt(
    connection: &Connection,
    receipt: &ReceiptRecord,
) -> Result<RecordOutcome, ReceiptError> {
    if receipt.event_count < 0 {
        return Err(ReceiptError::InvalidEventCount(receipt.event_count));
    }
    let inserted = connection.execute(
        "INSERT INTO agenturm_ingest_receipts
            (request_id, source_id, batch_digest, event_count)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(request_id) DO NOTHING",
        params![
            receipt.request_id,
            receipt.source_id,
            receipt.batch_digest,
            receipt.event_count
        ],
    )?;
    if inserted == 1 {
        return Ok(RecordOutcome::Inserted);
    }
    let existing = receipt_for_request(connection, &receipt.request_id)?.ok_or(
        ReceiptError::CorruptState("receipt conflict did not resolve to a row"),
    )?;
    if existing.source_id == receipt.source_id && existing.batch_digest == receipt.batch_digest {
        Ok(RecordOutcome::Replay)
    } else {
        Err(ReceiptError::ReceiptConflict)
    }
}

/// Allocates one unique history batch sequence for a new request receipt.
pub fn record_history_batch(
    connection: &Connection,
    request_id: &str,
    admitted_at_unix_ns: i64,
) -> Result<HistorySequence, ReceiptError> {
    if admitted_at_unix_ns < 0 {
        return Err(ReceiptError::InvalidTimestamp(admitted_at_unix_ns));
    }
    if receipt_for_request(connection, request_id)?.is_none() {
        return Err(ReceiptError::MissingReceipt {
            request_id: request_id.to_owned(),
        });
    }
    if history_sequence_for_request(connection, request_id)?.is_some() {
        return Err(ReceiptError::DuplicateHistoryBatch {
            request_id: request_id.to_owned(),
        });
    }
    connection.execute(
        "INSERT INTO agenturm_history_batches (request_id, admitted_at_unix_ns)
         VALUES (?1, ?2)",
        params![request_id, admitted_at_unix_ns],
    )?;
    history_sequence_for_request(connection, request_id)?.ok_or(ReceiptError::CorruptState(
        "inserted history batch could not be read back",
    ))
}

/// Allocates a history batch at a caller-supplied unique sequence.
///
/// Callers that coordinate a global history snapshot watermark can allocate
/// the sequence first and then record the exact batch identity here.
pub fn record_history_batch_with_sequence(
    connection: &Connection,
    request_id: &str,
    sequence: HistorySequence,
    admitted_at_unix_ns: i64,
) -> Result<HistorySequence, ReceiptError> {
    if admitted_at_unix_ns < 0 {
        return Err(ReceiptError::InvalidTimestamp(admitted_at_unix_ns));
    }
    if receipt_for_request(connection, request_id)?.is_none() {
        return Err(ReceiptError::MissingReceipt {
            request_id: request_id.to_owned(),
        });
    }
    if history_sequence_for_request(connection, request_id)?.is_some() {
        return Err(ReceiptError::DuplicateHistoryBatch {
            request_id: request_id.to_owned(),
        });
    }
    if request_id_for_sequence(connection, sequence)?.is_some() {
        return Err(ReceiptError::DuplicateHistorySequence(sequence.get()));
    }
    connection.execute(
        "INSERT INTO agenturm_history_batches (sequence, request_id, admitted_at_unix_ns)
         VALUES (?1, ?2, ?3)",
        params![sequence.get(), request_id, admitted_at_unix_ns],
    )?;
    Ok(sequence)
}

/// Resolves external request identity to its exact history batch sequence.
pub fn history_sequence_for_request(
    connection: &Connection,
    request_id: &str,
) -> Result<Option<HistorySequence>, ReceiptError> {
    let sequence: Option<HistorySequence> = connection
        .query_row(
            "SELECT sequence FROM agenturm_history_batches WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(sequence)
}

/// Resolves a unique history batch sequence back to external request identity.
pub fn request_id_for_sequence(
    connection: &Connection,
    sequence: HistorySequence,
) -> Result<Option<String>, ReceiptError> {
    let request_id: Option<String> = connection
        .query_row(
            "SELECT request_id FROM agenturm_history_batches WHERE sequence = ?1",
            [sequence.get()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(request_id)
}

fn checked_batch_record(
    sequence: HistorySequence,
    request_id: String,
    admitted_at_unix_ns: i64,
) -> Result<BatchRecord, ReceiptError> {
    if admitted_at_unix_ns < 0 {
        return Err(ReceiptError::InvalidTimestamp(admitted_at_unix_ns));
    }
    Ok(BatchRecord {
        sequence,
        request_id,
        admitted_at_unix_ns,
    })
}

/// Reads a history batch mapping by external request identity.
pub fn batch_for_request(
    connection: &Connection,
    request_id: &str,
) -> Result<Option<BatchRecord>, ReceiptError> {
    let raw: Option<(HistorySequence, String, i64)> = connection
        .query_row(
            "SELECT sequence, request_id, admitted_at_unix_ns
             FROM agenturm_history_batches WHERE request_id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    raw.map(|(sequence, request_id, admitted_at)| {
        checked_batch_record(sequence, request_id, admitted_at)
    })
    .transpose()
}

/// Reads a history batch mapping by unique sequence.
pub fn batch_for_sequence(
    connection: &Connection,
    sequence: HistorySequence,
) -> Result<Option<BatchRecord>, ReceiptError> {
    let raw: Option<(HistorySequence, String, i64)> = connection
        .query_row(
            "SELECT sequence, request_id, admitted_at_unix_ns
             FROM agenturm_history_batches WHERE sequence = ?1",
            [sequence.get()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    raw.map(|(sequence, request_id, admitted_at)| {
        checked_batch_record(sequence, request_id, admitted_at)
    })
    .transpose()
}

/// Resolves an observation's batch sequence reference to its external request.
pub fn observation_reference(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<ObservationReference>, ReceiptError> {
    let sequence: Option<HistorySequence> = connection
        .query_row(
            "SELECT history_sequence FROM agenturm_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_id, event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(history_sequence) = sequence else {
        return Ok(None);
    };
    let request_id: Option<String> = connection
        .query_row(
            "SELECT request_id FROM agenturm_history_batches WHERE sequence = ?1",
            [history_sequence.get()],
            |row| row.get(0),
        )
        .optional()?;
    match request_id {
        Some(request_id) => Ok(Some(ObservationReference {
            history_sequence,
            request_id,
        })),
        None => Err(ReceiptError::CorruptState(
            "observation references a missing history batch",
        )),
    }
}

/// Reads an observation digest as exact 32 BLOB bytes, rejecting corrupt rows.
pub fn observation_digest(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<Sha256Digest>, ReceiptError> {
    let digest: Option<Sha256Digest> = connection
        .query_row(
            "SELECT event_digest FROM agenturm_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_id, event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(digest)
}

/// Reads a retired observation digest as exact 32 BLOB bytes.
pub fn retired_observation_digest(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<Sha256Digest>, ReceiptError> {
    let digest: Option<Sha256Digest> = connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_id, event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(digest)
}

/// Records a retired observation digest. Repeating the same key and digest is
/// a zero-write replay; a changed digest conflicts.
pub fn record_retired_observation(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
    event_digest: Sha256Digest,
) -> Result<RecordOutcome, ReceiptError> {
    let inserted = connection.execute(
        "INSERT INTO agenturm_retired_observations
            (source_id, event_id, revision, event_digest)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source_id, event_id, revision) DO NOTHING",
        params![source_id, event_id, i64::from(revision), event_digest],
    )?;
    if inserted == 1 {
        return Ok(RecordOutcome::Inserted);
    }
    let existing = retired_observation_digest(connection, source_id, event_id, revision)?.ok_or(
        ReceiptError::CorruptState("retired observation conflict did not resolve to a row"),
    )?;
    if existing == event_digest {
        Ok(RecordOutcome::Replay)
    } else {
        Err(ReceiptError::EventConflict {
            event_id: event_id.to_owned(),
        })
    }
}

fn validate_compact_admission(admission: &CompactBatchAdmission) -> Result<(), ReceiptError> {
    if admission.admitted_at_unix_ns < 0 {
        return Err(ReceiptError::InvalidTimestamp(
            admission.admitted_at_unix_ns,
        ));
    }
    let mut keys = BTreeSet::new();
    for observation in &admission.observations {
        if observation.observed_at_unix_ns < 0 {
            return Err(ReceiptError::InvalidTimestamp(
                observation.observed_at_unix_ns,
            ));
        }
        if !keys.insert((observation.event_id.as_str(), observation.revision)) {
            return Err(ReceiptError::InvalidBatch(
                "duplicate event ID and revision within batch",
            ));
        }
        match observation.scope {
            CompactScope::Source => {
                if observation.session_id.is_some()
                    || observation.worker_id.is_some()
                    || observation.turn_id.is_some()
                    || observation.operation_id.is_some()
                {
                    return Err(ReceiptError::InvalidBatch(
                        "source-scoped observation carries session identity",
                    ));
                }
            }
            CompactScope::Session => {
                if observation.session_id.is_none() {
                    return Err(ReceiptError::InvalidBatch(
                        "session-scoped observation requires a session ID",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Admits one compact batch inside a caller-owned write transaction.
///
/// Repeating the same external request and canonical batch digest inserts zero
/// rows and reuses the existing history sequence. Changed digests or sources
/// conflict without writing. The caller must keep the transaction open so any
/// later error rolls back every receipt, batch and observation write.
pub fn admit_compact_batch_in(
    connection: &Connection,
    admission: &CompactBatchAdmission,
) -> Result<AdmissionOutcome, ReceiptError> {
    validate_compact_admission(admission)?;
    if let Some(existing) = receipt_for_request(connection, &admission.request_id)? {
        if existing.source_id == admission.source_id
            && existing.batch_digest == admission.batch_digest
        {
            let sequence = history_sequence_for_request(connection, &admission.request_id)?
                .ok_or_else(|| ReceiptError::MissingHistoryBatch {
                    request_id: admission.request_id.clone(),
                })?;
            return Ok(AdmissionOutcome::Replay { sequence });
        }
        return Err(ReceiptError::ReceiptConflict);
    }
    if history_sequence_for_request(connection, &admission.request_id)?.is_some() {
        return Err(ReceiptError::CorruptState(
            "history batch exists without its receipt",
        ));
    }
    let event_count = i64::try_from(admission.observations.len())
        .map_err(|_| ReceiptError::InvalidEventCount(i64::MAX))?;
    let receipt = ReceiptRecord::new(
        admission.request_id.clone(),
        admission.source_id.clone(),
        admission.batch_digest,
        event_count,
    )?;
    if record_receipt(connection, &receipt)? == RecordOutcome::Replay {
        let sequence = history_sequence_for_request(connection, &admission.request_id)?
            .ok_or_else(|| ReceiptError::MissingHistoryBatch {
                request_id: admission.request_id.clone(),
            })?;
        return Ok(AdmissionOutcome::Replay { sequence });
    }
    let sequence = record_history_batch(
        connection,
        &admission.request_id,
        admission.admitted_at_unix_ns,
    )?;
    let mut inserted = 0usize;
    for observation in &admission.observations {
        let prior: Option<Sha256Digest> = connection.query_row(
            "SELECT COALESCE(
                (SELECT event_digest FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3),
                (SELECT event_digest FROM agenturm_retired_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3))",
            params![
                admission.source_id,
                observation.event_id,
                i64::from(observation.revision)
            ],
            |row| row.get(0),
        )?;
        if let Some(prior) = prior {
            if prior == observation.event_digest {
                continue;
            }
            return Err(ReceiptError::EventConflict {
                event_id: observation.event_id.clone(),
            });
        }
        connection.execute(
            "INSERT INTO agenturm_observations
                (source_id, event_id, revision, history_sequence, event_digest,
                 scope, session_id, worker_id, turn_id, operation_id,
                 observed_at_unix_ns, kind_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                admission.source_id,
                observation.event_id,
                i64::from(observation.revision),
                sequence.get(),
                observation.event_digest,
                observation.scope.as_str(),
                observation.session_id,
                observation.worker_id,
                observation.turn_id,
                observation.operation_id,
                observation.observed_at_unix_ns,
                observation.kind_json
            ],
        )?;
        inserted += 1;
    }
    Ok(AdmissionOutcome::Committed { sequence, inserted })
}

/// Atomically admits one compact batch in an immediate writer transaction.
pub fn admit_compact_batch(
    connection: &mut Connection,
    admission: &CompactBatchAdmission,
) -> Result<AdmissionOutcome, ReceiptError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = admit_compact_batch_in(&transaction, admission)?;
    transaction.commit()?;
    Ok(outcome)
}
