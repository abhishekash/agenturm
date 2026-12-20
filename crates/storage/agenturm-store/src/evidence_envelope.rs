//! Deterministic v4 envelope for one archived evidence record.
//!
//! This is a record-level format and does not change the D02 block frame. The
//! enclosing `EvidenceOwner` binds source, optional session (and therefore
//! source/session scope), and access domain. This envelope binds the exact
//! admitted event locator and identity to its opaque evidence payload.

#![allow(dead_code)]
//!
//! The binary layout is `magic[8]`, version `u8`, flags `u8`, positive history
//! sequence `u64 LE`, observed timestamp `u64 LE`, revision `u32 LE`, event ID
//! length `u16 LE` plus UTF-8 bytes, three optional identity strings, the
//! 32-byte event digest, and payload length `u32 LE` plus exact payload bytes.
//! Each optional string uses a presence byte (`0` absent, `1` present); a
//! present value is followed by a `u16 LE` length and UTF-8 bytes.

use std::fmt::{self, Display, Formatter};
use std::str;

/// Magic identifying a v4 archived-record envelope.
pub const ENVELOPE_MAGIC: [u8; 8] = *b"AGURMREC";
/// Version encoded in every v4 archived-record envelope.
pub const ENVELOPE_VERSION: u8 = 4;
/// Maximum event ID length, matching the admitted source event bound.
pub const MAX_EVENT_ID_BYTES: usize = 256;
/// Maximum optional worker, turn, or operation ID length.
pub const MAX_IDENTITY_ID_BYTES: usize = 512;
/// Maximum complete envelope size accepted by the D02 block record bound.
pub const MAX_ENVELOPE_BYTES: usize = 256 * 1024 - 4;

const MAX_ENVELOPE_METADATA_BYTES: usize = ENVELOPE_MAGIC.len()
    + 1 // version
    + 1 // flags
    + 8 // history sequence
    + 8 // observed timestamp
    + 4 // revision
    + 2 // event ID length
    + MAX_EVENT_ID_BYTES
    + 3 * (1 + 2 + MAX_IDENTITY_ID_BYTES) // optional identity strings
    + 32 // event digest
    + 4; // payload length

/// Conservative payload bound when every identity field is at its bound.
///
/// Shorter identities may use more of the enclosing record bound; encoding and
/// decoding enforce the complete envelope size against the actual metadata.
pub const MAX_PAYLOAD_BYTES: usize = MAX_ENVELOPE_BYTES - MAX_ENVELOPE_METADATA_BYTES;
const MIN_ENVELOPE_METADATA_BYTES: usize = ENVELOPE_MAGIC.len()
    + 1 // version
    + 1 // flags
    + 8 // history sequence
    + 8 // observed timestamp
    + 4 // revision
    + 2 // event ID length
    + 1 // shortest valid event ID
    + 3 // absent optional identity tags
    + 32 // event digest
    + 4; // payload length
const MAX_POSSIBLE_PAYLOAD_BYTES: usize = MAX_ENVELOPE_BYTES - MIN_ENVELOPE_METADATA_BYTES;

/// Exact metadata needed to locate one admitted event after archival.
#[derive(Clone, Eq, PartialEq)]
pub struct EvidenceEnvelopeV4 {
    /// Positive global history-batch sequence.
    pub history_sequence: u64,
    /// Exact observed timestamp in Unix nanoseconds.
    pub observed_at_unix_ns: u64,
    /// Source-native event identity.
    pub event_id: String,
    /// Source-native revision.
    pub revision: u32,
    /// Full SHA-256 digest calculated during admission.
    pub event_digest: [u8; 32],
    /// Optional source-native worker identity.
    pub worker_id: Option<String>,
    /// Optional source-native turn identity.
    pub turn_id: Option<String>,
    /// Optional source-native operation identity.
    pub operation_id: Option<String>,
    /// Opaque evidence bytes; the envelope does not interpret or rewrite them.
    pub payload: Vec<u8>,
}

impl fmt::Debug for EvidenceEnvelopeV4 {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EvidenceEnvelopeV4")
            .field("history_sequence", &self.history_sequence)
            .field("observed_at_unix_ns", &self.observed_at_unix_ns)
            .field("event_id", &self.event_id)
            .field("revision", &self.revision)
            .field("event_digest", &self.event_digest)
            .field("worker_id", &self.worker_id)
            .field("turn_id", &self.turn_id)
            .field("operation_id", &self.operation_id)
            .field("payload_len", &self.payload.len())
            .field("payload", &"[REDACTED]")
            .finish()
    }
}

/// Deterministic envelope encoding and decoding failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnvelopeError {
    InvalidMagic,
    UnsupportedVersion(u8),
    UnsupportedFlags(u8),
    InvalidHistorySequence,
    TimestampOutOfRange,
    InvalidIdentity(&'static str),
    InvalidUtf8(&'static str),
    Truncated,
    TrailingData,
    PayloadTooLarge { bytes: usize, limit: usize },
    EnvelopeTooLarge { bytes: usize, limit: usize },
    LengthOverflow,
}

impl Display for EnvelopeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => formatter.write_str("invalid evidence envelope magic"),
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported evidence envelope version {version}")
            }
            Self::UnsupportedFlags(flags) => {
                write!(formatter, "unsupported evidence envelope flags {flags}")
            }
            Self::InvalidHistorySequence => {
                formatter.write_str("history sequence must be a positive SQLite integer")
            }
            Self::TimestampOutOfRange => {
                formatter.write_str("observed timestamp exceeds SQLite's signed range")
            }
            Self::InvalidIdentity(field) => {
                write!(formatter, "invalid evidence envelope identity {field}")
            }
            Self::InvalidUtf8(field) => {
                write!(formatter, "evidence envelope {field} is not valid UTF-8")
            }
            Self::Truncated => formatter.write_str("evidence envelope is truncated"),
            Self::TrailingData => formatter.write_str("evidence envelope has trailing bytes"),
            Self::PayloadTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "evidence payload is {bytes} bytes; limit is {limit}"
                )
            }
            Self::EnvelopeTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "evidence envelope is {bytes} bytes; limit is {limit}"
                )
            }
            Self::LengthOverflow => formatter.write_str("evidence envelope length overflow"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

impl EvidenceEnvelopeV4 {
    /// Encodes this record using fixed little-endian integers and explicit
    /// presence tags for optional identity fields.
    pub fn encode(&self) -> Result<Vec<u8>, EnvelopeError> {
        validate_sequence(self.history_sequence)?;
        validate_timestamp(self.observed_at_unix_ns)?;
        validate_identifier("event_id", &self.event_id, MAX_EVENT_ID_BYTES)?;
        validate_optional_identifier("worker_id", self.worker_id.as_deref())?;
        validate_optional_identifier("turn_id", self.turn_id.as_deref())?;
        validate_optional_identifier("operation_id", self.operation_id.as_deref())?;
        if self.payload.len() > MAX_POSSIBLE_PAYLOAD_BYTES {
            return Err(EnvelopeError::PayloadTooLarge {
                bytes: self.payload.len(),
                limit: MAX_POSSIBLE_PAYLOAD_BYTES,
            });
        }

        let total_len = encoded_len(self)?;
        if total_len > MAX_ENVELOPE_BYTES {
            return Err(EnvelopeError::EnvelopeTooLarge {
                bytes: total_len,
                limit: MAX_ENVELOPE_BYTES,
            });
        }
        let event_id_len =
            u16::try_from(self.event_id.len()).map_err(|_| EnvelopeError::LengthOverflow)?;
        let payload_len =
            u32::try_from(self.payload.len()).map_err(|_| EnvelopeError::LengthOverflow)?;
        let mut bytes = Vec::with_capacity(total_len);
        bytes.extend_from_slice(&ENVELOPE_MAGIC);
        bytes.push(ENVELOPE_VERSION);
        bytes.push(0); // No flags are defined in v4.
        bytes.extend_from_slice(&self.history_sequence.to_le_bytes());
        bytes.extend_from_slice(&self.observed_at_unix_ns.to_le_bytes());
        bytes.extend_from_slice(&self.revision.to_le_bytes());
        bytes.extend_from_slice(&event_id_len.to_le_bytes());
        bytes.extend_from_slice(self.event_id.as_bytes());
        encode_optional_identifier(&mut bytes, self.worker_id.as_deref())?;
        encode_optional_identifier(&mut bytes, self.turn_id.as_deref())?;
        encode_optional_identifier(&mut bytes, self.operation_id.as_deref())?;
        bytes.extend_from_slice(&self.event_digest);
        bytes.extend_from_slice(&payload_len.to_le_bytes());
        bytes.extend_from_slice(&self.payload);
        debug_assert_eq!(bytes.len(), total_len);
        Ok(bytes)
    }

    /// Decodes one complete v4 envelope, validating every length before
    /// allocating owned strings or payload bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, EnvelopeError> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(EnvelopeError::EnvelopeTooLarge {
                bytes: bytes.len(),
                limit: MAX_ENVELOPE_BYTES,
            });
        }
        let mut reader = Reader::new(bytes);
        if reader.take(ENVELOPE_MAGIC.len())? != ENVELOPE_MAGIC {
            return Err(EnvelopeError::InvalidMagic);
        }
        let version = reader.u8()?;
        if version != ENVELOPE_VERSION {
            return Err(EnvelopeError::UnsupportedVersion(version));
        }
        let flags = reader.u8()?;
        if flags != 0 {
            return Err(EnvelopeError::UnsupportedFlags(flags));
        }

        let history_sequence = reader.u64()?;
        validate_sequence(history_sequence)?;
        let observed_at_unix_ns = reader.u64()?;
        validate_timestamp(observed_at_unix_ns)?;
        let revision = reader.u32()?;
        let event_id = reader.identifier("event_id", MAX_EVENT_ID_BYTES)?;
        let worker_id = reader.optional_identifier("worker_id")?;
        let turn_id = reader.optional_identifier("turn_id")?;
        let operation_id = reader.optional_identifier("operation_id")?;
        let event_digest = reader
            .take(32)?
            .try_into()
            .expect("reader returned exactly the requested digest length");
        let payload_len =
            usize::try_from(reader.u32()?).map_err(|_| EnvelopeError::LengthOverflow)?;
        if payload_len > MAX_POSSIBLE_PAYLOAD_BYTES {
            return Err(EnvelopeError::PayloadTooLarge {
                bytes: payload_len,
                limit: MAX_POSSIBLE_PAYLOAD_BYTES,
            });
        }
        let payload = reader.take(payload_len)?.to_vec();
        if !reader.is_at_end() {
            return Err(EnvelopeError::TrailingData);
        }

        Ok(Self {
            history_sequence,
            observed_at_unix_ns,
            event_id,
            revision,
            event_digest,
            worker_id,
            turn_id,
            operation_id,
            payload,
        })
    }
}

fn encoded_len(envelope: &EvidenceEnvelopeV4) -> Result<usize, EnvelopeError> {
    let mut length = ENVELOPE_MAGIC
        .len()
        .checked_add(1 + 1 + 8 + 8 + 4 + 2)
        .and_then(|length| length.checked_add(envelope.event_id.len()))
        .and_then(|length| length.checked_add(32 + 4 + envelope.payload.len()))
        .ok_or(EnvelopeError::LengthOverflow)?;
    for identity in [
        envelope.worker_id.as_deref(),
        envelope.turn_id.as_deref(),
        envelope.operation_id.as_deref(),
    ] {
        length = length.checked_add(1).ok_or(EnvelopeError::LengthOverflow)?;
        if let Some(identity) = identity {
            length = length
                .checked_add(2 + identity.len())
                .ok_or(EnvelopeError::LengthOverflow)?;
        }
    }
    Ok(length)
}

fn validate_sequence(sequence: u64) -> Result<(), EnvelopeError> {
    if sequence == 0 || sequence > i64::MAX as u64 {
        return Err(EnvelopeError::InvalidHistorySequence);
    }
    Ok(())
}

fn validate_timestamp(timestamp: u64) -> Result<(), EnvelopeError> {
    if timestamp > i64::MAX as u64 {
        return Err(EnvelopeError::TimestampOutOfRange);
    }
    Ok(())
}

fn validate_optional_identifier(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), EnvelopeError> {
    if let Some(value) = value {
        validate_identifier(field, value, MAX_IDENTITY_ID_BYTES)?;
    }
    Ok(())
}

/// Matches the source-native identifier contract: non-empty ASCII identifiers
/// beginning with an alphanumeric byte and containing only `._:/-` otherwise.
fn validate_identifier(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), EnvelopeError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > max_bytes
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(byte))
    {
        return Err(EnvelopeError::InvalidIdentity(field));
    }
    Ok(())
}

fn encode_optional_identifier(
    bytes: &mut Vec<u8>,
    value: Option<&str>,
) -> Result<(), EnvelopeError> {
    match value {
        None => bytes.push(0),
        Some(value) => {
            validate_identifier("optional", value, MAX_IDENTITY_ID_BYTES)?;
            let length = u16::try_from(value.len()).map_err(|_| EnvelopeError::LengthOverflow)?;
            bytes.push(1);
            bytes.extend_from_slice(&length.to_le_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
    }
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], EnvelopeError> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(EnvelopeError::LengthOverflow)?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or(EnvelopeError::Truncated)?;
        self.offset = end;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, EnvelopeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, EnvelopeError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect(
            "reader returned exactly the requested integer length",
        )))
    }

    fn u32(&mut self) -> Result<u32, EnvelopeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect(
            "reader returned exactly the requested integer length",
        )))
    }

    fn u64(&mut self) -> Result<u64, EnvelopeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect(
            "reader returned exactly the requested integer length",
        )))
    }

    fn identifier(
        &mut self,
        field: &'static str,
        max_bytes: usize,
    ) -> Result<String, EnvelopeError> {
        let length = usize::from(self.u16()?);
        if length > max_bytes {
            return Err(EnvelopeError::InvalidIdentity(field));
        }
        let text =
            str::from_utf8(self.take(length)?).map_err(|_| EnvelopeError::InvalidUtf8(field))?;
        validate_identifier(field, text, max_bytes)?;
        Ok(text.to_owned())
    }

    fn optional_identifier(
        &mut self,
        field: &'static str,
    ) -> Result<Option<String>, EnvelopeError> {
        match self.u8()? {
            0 => Ok(None),
            1 => self.identifier(field, MAX_IDENTITY_ID_BYTES).map(Some),
            _ => Err(EnvelopeError::InvalidIdentity(field)),
        }
    }

    fn is_at_end(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> EvidenceEnvelopeV4 {
        EvidenceEnvelopeV4 {
            history_sequence: 42,
            observed_at_unix_ns: 123_456,
            event_id: "event/abc-1".into(),
            revision: 7,
            event_digest: [0xa5; 32],
            worker_id: Some("worker:one".into()),
            turn_id: None,
            operation_id: Some("operation-3".into()),
            payload: b"opaque evidence bytes\0stay exact".to_vec(),
        }
    }

    fn encode_sample() -> Vec<u8> {
        sample().encode().expect("encode sample envelope")
    }

    #[test]
    fn v4_envelope_round_trips_exact_metadata_and_payload() {
        let envelope = sample();
        let encoded = envelope.encode().expect("encode envelope");
        assert_eq!(EvidenceEnvelopeV4::decode(&encoded), Ok(envelope));
    }

    #[test]
    fn v4_envelope_preserves_absent_identity_and_rejects_empty_identity() {
        let mut absent = sample();
        absent.worker_id = None;
        let decoded = EvidenceEnvelopeV4::decode(&absent.encode().expect("encode absent identity"))
            .expect("decode absent identity");
        assert_eq!(decoded.worker_id, None);

        let mut empty = sample();
        empty.worker_id = Some(String::new());
        assert_eq!(
            empty.encode(),
            Err(EnvelopeError::InvalidIdentity("worker_id"))
        );
    }

    #[test]
    fn v4_envelope_keeps_digest_and_sequence_exact() {
        let mut envelope = sample();
        envelope.history_sequence = 1;
        envelope.event_digest = std::array::from_fn(|index| index as u8);
        let decoded = EvidenceEnvelopeV4::decode(&envelope.encode().expect("encode envelope"))
            .expect("decode envelope");
        assert_eq!(decoded.history_sequence, 1);
        assert_eq!(decoded.event_digest, envelope.event_digest);
    }

    #[test]
    fn v4_envelope_debug_redacts_opaque_payload() {
        let mut envelope = sample();
        envelope.payload = b"private sentinel".to_vec();
        let debug = format!("{envelope:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(debug.contains("payload_len"));
        assert!(!debug.contains("private sentinel"));
    }

    #[test]
    fn v4_envelope_rejects_zero_or_out_of_range_sequence() {
        let mut envelope = sample();
        envelope.history_sequence = 0;
        assert_eq!(
            envelope.encode(),
            Err(EnvelopeError::InvalidHistorySequence)
        );

        let mut encoded = encode_sample();
        encoded[10..18].copy_from_slice(&0_u64.to_le_bytes());
        assert_eq!(
            EvidenceEnvelopeV4::decode(&encoded),
            Err(EnvelopeError::InvalidHistorySequence)
        );
    }

    #[test]
    fn v4_envelope_rejects_unknown_version_and_flags() {
        let mut encoded = encode_sample();
        encoded[8] = ENVELOPE_VERSION + 1;
        assert_eq!(
            EvidenceEnvelopeV4::decode(&encoded),
            Err(EnvelopeError::UnsupportedVersion(ENVELOPE_VERSION + 1))
        );

        let mut encoded = encode_sample();
        encoded[9] = 1;
        assert_eq!(
            EvidenceEnvelopeV4::decode(&encoded),
            Err(EnvelopeError::UnsupportedFlags(1))
        );
    }

    #[test]
    fn v4_envelope_rejects_every_truncated_prefix_and_trailing_bytes() {
        let encoded = encode_sample();
        for end in 0..encoded.len() {
            assert!(
                EvidenceEnvelopeV4::decode(&encoded[..end]).is_err(),
                "prefix length {end} must be rejected"
            );
        }

        let mut trailing = encoded;
        trailing.push(0);
        assert_eq!(
            EvidenceEnvelopeV4::decode(&trailing),
            Err(EnvelopeError::TrailingData)
        );
    }

    #[test]
    fn v4_envelope_rejects_invalid_utf8_and_invalid_identity() {
        let mut encoded = encode_sample();
        // Header is 32 bytes before event_id; replace its first byte with
        // invalid UTF-8 while keeping all declared lengths unchanged.
        encoded[32] = 0xff;
        assert_eq!(
            EvidenceEnvelopeV4::decode(&encoded),
            Err(EnvelopeError::InvalidUtf8("event_id"))
        );

        let mut invalid = sample();
        invalid.turn_id = Some("not valid".into());
        assert_eq!(
            invalid.encode(),
            Err(EnvelopeError::InvalidIdentity("turn_id"))
        );
    }

    #[test]
    fn v4_envelope_rejects_oversized_payload_and_envelope() {
        let mut envelope = sample();
        envelope.payload = vec![0; MAX_POSSIBLE_PAYLOAD_BYTES + 1];
        assert_eq!(
            envelope.encode(),
            Err(EnvelopeError::PayloadTooLarge {
                bytes: MAX_POSSIBLE_PAYLOAD_BYTES + 1,
                limit: MAX_POSSIBLE_PAYLOAD_BYTES,
            })
        );

        let too_large = vec![0; MAX_ENVELOPE_BYTES + 1];
        assert_eq!(
            EvidenceEnvelopeV4::decode(&too_large),
            Err(EnvelopeError::EnvelopeTooLarge {
                bytes: MAX_ENVELOPE_BYTES + 1,
                limit: MAX_ENVELOPE_BYTES,
            })
        );

        let mut encoded = encode_sample();
        // The payload length follows the fixed header, event ID, three
        // optional identities, and the 32-byte event digest.
        let payload_length_offset = encoded.len() - sample().payload.len() - 4;
        encoded[payload_length_offset..payload_length_offset + 4]
            .copy_from_slice(&((MAX_POSSIBLE_PAYLOAD_BYTES + 1) as u32).to_le_bytes());
        assert_eq!(
            EvidenceEnvelopeV4::decode(&encoded),
            Err(EnvelopeError::PayloadTooLarge {
                bytes: MAX_POSSIBLE_PAYLOAD_BYTES + 1,
                limit: MAX_POSSIBLE_PAYLOAD_BYTES,
            })
        );
    }

    #[test]
    fn v4_envelope_accepts_exact_maximum_size() {
        let identifier = |first: char, length: usize| {
            std::iter::once(first)
                .chain(std::iter::repeat_n('x', length - 1))
                .collect::<String>()
        };
        let envelope = EvidenceEnvelopeV4 {
            history_sequence: i64::MAX as u64,
            observed_at_unix_ns: i64::MAX as u64,
            event_id: identifier('e', MAX_EVENT_ID_BYTES),
            revision: u32::MAX,
            event_digest: [0xff; 32],
            worker_id: Some(identifier('w', MAX_IDENTITY_ID_BYTES)),
            turn_id: Some(identifier('t', MAX_IDENTITY_ID_BYTES)),
            operation_id: Some(identifier('o', MAX_IDENTITY_ID_BYTES)),
            payload: vec![0x5a; MAX_PAYLOAD_BYTES],
        };
        let encoded = envelope.encode().expect("encode maximum-size envelope");
        assert_eq!(encoded.len(), MAX_ENVELOPE_BYTES);
        assert_eq!(EvidenceEnvelopeV4::decode(&encoded), Ok(envelope));
    }

    #[test]
    fn v4_envelope_short_identities_can_use_remaining_record_capacity() {
        let envelope = EvidenceEnvelopeV4 {
            history_sequence: 1,
            observed_at_unix_ns: 0,
            event_id: "e".into(),
            revision: 0,
            event_digest: [0x5a; 32],
            worker_id: None,
            turn_id: None,
            operation_id: None,
            payload: vec![0x33; MAX_POSSIBLE_PAYLOAD_BYTES],
        };
        let encoded = envelope.encode().expect("encode to exact record limit");
        assert_eq!(encoded.len(), MAX_ENVELOPE_BYTES);
        assert_eq!(EvidenceEnvelopeV4::decode(&encoded), Ok(envelope));
    }

    #[test]
    fn v4_envelope_rejects_invalid_timestamp() {
        let mut envelope = sample();
        envelope.observed_at_unix_ns = i64::MAX as u64 + 1;
        assert_eq!(envelope.encode(), Err(EnvelopeError::TimestampOutOfRange));
    }
}
