//! Bounded, versioned Zstd block codec for archived evidence.
//!
//! A block is one deterministic frame:
//!
//! ```text
//! offset size field
//! 0      8    magic = b"AGURMBLK"
//! 8      1    frame version = 1
//! 9      1    codec ID = 1 (independent Zstd frame, level 3)
//! 10     1    flags = 0
//! 11     1    reserved = 0
//! 12     4    record count (u32 LE, 1..=128)
//! 16     4    declared uncompressed payload length (u32 LE, 1..=262144)
//! 20     4    compressed payload length (u32 LE, 1..=524288)
//! 24     32   SHA-256 of the uncompressed payload
//! 56     ...  independent Zstd level-3 frame (no dictionary)
//! ```
//!
//! The uncompressed payload is the ordered sequence of records, each framed as
//! a `u32` little-endian byte length followed by the exact record bytes. Every
//! block is compressed independently so no shared dictionary or cross-block
//! state exists. Decoding validates all header fields and limits before
//! allocation, rejects legacy Zstd magic and standard frame headers declaring a
//! window above 256 KiB before invoking the Zstd C decoder, then streams
//! decompression into a bounded buffer capped at the declared length and
//! rejects trailing compressed or uncompressed data. The `zstd` dependency is
//! built with `default-features = false` so legacy formats are not compiled.

use sha2::{Digest, Sha256};
use std::fmt::{self, Display, Formatter};
use std::io::{Read, Write};

/// Frame magic identifying an Agenturm evidence block.
pub const FRAME_MAGIC: [u8; 8] = *b"AGURMBLK";
/// Current frame format version.
pub const FRAME_VERSION: u8 = 1;
/// Codec ID for an independent Zstd frame compressed at level 3.
pub const CODEC_ID_ZSTD_LEVEL_3: u8 = 1;
/// Compression level used for every block.
pub const ZSTD_LEVEL: i32 = 3;
/// Maximum Zstd window log accepted while decoding a bounded block.
pub const ZSTD_WINDOW_LOG_MAX: u32 = 18;
/// Maximum Zstd window size accepted while decoding a bounded block.
pub const MAX_ZSTD_WINDOW_BYTES: usize = 1 << ZSTD_WINDOW_LOG_MAX;
/// Fixed frame header length in bytes.
pub const HEADER_BYTES: usize = 56;
/// Stack scratch buffer bytes used while streaming decompression into the
/// bounded output buffer.
pub const DECOMPRESS_STACK_SCRATCH_BYTES: usize = 16 * 1024;
/// Bytes in each uncompressed record length prefix.
pub const RECORD_LEN_BYTES: usize = 4;
/// Maximum observations in one block.
pub const MAX_BLOCK_RECORDS: usize = 128;
/// Maximum canonical uncompressed payload bytes in one block.
pub const MAX_BLOCK_UNCOMPRESSED_BYTES: usize = 256 * 1024;
/// Maximum compressed payload bytes accepted in one block.
pub const MAX_BLOCK_COMPRESSED_BYTES: usize = 512 * 1024;
/// Maximum complete frame bytes accepted for one block.
pub const MAX_BLOCK_FRAME_BYTES: usize = HEADER_BYTES + MAX_BLOCK_COMPRESSED_BYTES;
/// Maximum raw record bytes that fit in one block after length framing.
pub const MAX_RECORD_BYTES: usize = MAX_BLOCK_UNCOMPRESSED_BYTES - RECORD_LEN_BYTES;

const OFF_VERSION: usize = 8;
const OFF_CODEC: usize = 9;
const OFF_FLAGS: usize = 10;
const OFF_RESERVED: usize = 11;
const OFF_RECORD_COUNT: usize = 12;
const OFF_UNCOMPRESSED_LEN: usize = 16;
const OFF_COMPRESSED_LEN: usize = 20;
const OFF_CHECKSUM: usize = 24;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// Legacy v0.1-v0.7 magic numbers, including both v0.1 byte orders.
/// Frames with these magic values are never valid codec-ID-1 payloads.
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

/// Deterministic failures from block encoding, decoding and batch routing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CodecError {
    EmptyBlock,
    TooManyRecords { count: usize, limit: usize },
    BlockTooLarge { bytes: usize, limit: usize },
    RecordLengthOverflow,
    InvalidMagic,
    UnsupportedVersion(u8),
    UnsupportedCodec(u8),
    UnsupportedFlags(u8),
    InvalidReserved,
    InvalidRecordCount(u32),
    InvalidUncompressedLength(u32),
    InvalidCompressedLength(u32),
    Truncated,
    TrailingData,
    LegacyZstdUnsupported,
    ZstdWindowTooLarge { window_size: u64, limit: u64 },
    CorruptPayload,
    ChecksumMismatch,
    ExpansionExceedsDeclared,
    DeclaredLengthMismatch,
    InvalidRecordFraming,
    CompressionFailed,
}

impl Display for CodecError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBlock => write!(formatter, "evidence block is empty"),
            Self::TooManyRecords { count, limit } => {
                write!(
                    formatter,
                    "evidence block has {count} records; limit is {limit}"
                )
            }
            Self::BlockTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "evidence block is {bytes} bytes; limit is {limit}"
                )
            }
            Self::RecordLengthOverflow => write!(formatter, "record length exceeds u32 framing"),
            Self::InvalidMagic => write!(formatter, "invalid evidence block magic"),
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported evidence frame version {version}")
            }
            Self::UnsupportedCodec(codec) => {
                write!(formatter, "unsupported evidence codec ID {codec}")
            }
            Self::UnsupportedFlags(flags) => {
                write!(formatter, "unsupported evidence frame flags {flags}")
            }
            Self::InvalidReserved => write!(formatter, "reserved evidence frame byte is nonzero"),
            Self::InvalidRecordCount(count) => {
                write!(formatter, "invalid evidence record count {count}")
            }
            Self::InvalidUncompressedLength(length) => {
                write!(formatter, "invalid declared uncompressed length {length}")
            }
            Self::InvalidCompressedLength(length) => {
                write!(formatter, "invalid compressed payload length {length}")
            }
            Self::Truncated => write!(formatter, "evidence block is truncated"),
            Self::TrailingData => write!(formatter, "evidence block has trailing data"),
            Self::LegacyZstdUnsupported => {
                write!(formatter, "legacy Zstd frames are not supported")
            }
            Self::ZstdWindowTooLarge { window_size, limit } => {
                write!(
                    formatter,
                    "Zstd frame window {window_size} exceeds the {limit}-byte limit"
                )
            }
            Self::CorruptPayload => write!(formatter, "evidence block payload is corrupt"),
            Self::ChecksumMismatch => write!(formatter, "evidence block checksum does not match"),
            Self::ExpansionExceedsDeclared => {
                write!(
                    formatter,
                    "evidence block expansion exceeds declared length"
                )
            }
            Self::DeclaredLengthMismatch => {
                write!(
                    formatter,
                    "evidence block length does not match declaration"
                )
            }
            Self::InvalidRecordFraming => {
                write!(formatter, "evidence block record framing is invalid")
            }
            Self::CompressionFailed => write!(formatter, "evidence block compression failed"),
        }
    }
}

impl std::error::Error for CodecError {}

/// A verified decoded block with its validated header metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedBlock {
    pub frame_version: u8,
    pub codec_id: u8,
    pub record_count: usize,
    pub records: Vec<Vec<u8>>,
    pub uncompressed_len: usize,
    pub compressed_len: usize,
    pub checksum: [u8; 32],
}

/// One valid record that cannot fit in a bounded block and stays in the hot path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OversizedRecord {
    pub index: usize,
    pub len: usize,
    pub framed_len: usize,
}

/// Deterministic batch routing result: bounded encoded blocks plus hot-path reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedBatch {
    pub blocks: Vec<Vec<u8>>,
    pub archived_record_count: usize,
    pub oversized: Vec<OversizedRecord>,
}

/// Whether a raw record can be framed inside one bounded block.
#[allow(dead_code)]
pub fn record_fits_block(record_len: usize) -> bool {
    checked_framed_len(record_len)
        .is_some_and(|framed_len| framed_len <= MAX_BLOCK_UNCOMPRESSED_BYTES)
}

fn checked_framed_len(record_len: usize) -> Option<usize> {
    if record_len > u32::MAX as usize {
        return None;
    }
    record_len.checked_add(RECORD_LEN_BYTES)
}

fn build_payload<R: AsRef<[u8]>>(records: &[R]) -> Result<Vec<u8>, CodecError> {
    if records.is_empty() {
        return Err(CodecError::EmptyBlock);
    }
    if records.len() > MAX_BLOCK_RECORDS {
        return Err(CodecError::TooManyRecords {
            count: records.len(),
            limit: MAX_BLOCK_RECORDS,
        });
    }
    let mut total = 0usize;
    for record in records {
        let record_len = record.as_ref().len();
        let framed_len = checked_framed_len(record_len).ok_or(CodecError::RecordLengthOverflow)?;
        total = total
            .checked_add(framed_len)
            .ok_or(CodecError::BlockTooLarge {
                bytes: usize::MAX,
                limit: MAX_BLOCK_UNCOMPRESSED_BYTES,
            })?;
        if total > MAX_BLOCK_UNCOMPRESSED_BYTES {
            return Err(CodecError::BlockTooLarge {
                bytes: total,
                limit: MAX_BLOCK_UNCOMPRESSED_BYTES,
            });
        }
    }
    let mut payload = Vec::with_capacity(total);
    for record in records {
        let bytes = record.as_ref();
        payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        payload.extend_from_slice(bytes);
    }
    debug_assert_eq!(payload.len(), total);
    Ok(payload)
}

fn compress_payload(payload: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)
        .map_err(|_| CodecError::CompressionFailed)?;
    encoder
        .window_log(ZSTD_WINDOW_LOG_MAX)
        .map_err(|_| CodecError::CompressionFailed)?;
    encoder
        .include_checksum(false)
        .map_err(|_| CodecError::CompressionFailed)?;
    encoder
        .set_pledged_src_size(Some(payload.len() as u64))
        .map_err(|_| CodecError::CompressionFailed)?;
    encoder
        .write_all(payload)
        .map_err(|_| CodecError::CompressionFailed)?;
    let compressed = encoder
        .finish()
        .map_err(|_| CodecError::CompressionFailed)?;
    if compressed.is_empty() || compressed.len() > MAX_BLOCK_COMPRESSED_BYTES {
        return Err(CodecError::BlockTooLarge {
            bytes: compressed.len(),
            limit: MAX_BLOCK_COMPRESSED_BYTES,
        });
    }
    Ok(compressed)
}

/// Encodes one bounded block containing 1..=128 records.
pub fn encode_block<R: AsRef<[u8]>>(records: &[R]) -> Result<Vec<u8>, CodecError> {
    let payload = build_payload(records)?;
    let checksum: [u8; 32] = Sha256::digest(&payload).into();
    let compressed = compress_payload(&payload)?;
    let uncompressed_len =
        u32::try_from(payload.len()).map_err(|_| CodecError::RecordLengthOverflow)?;
    let compressed_len =
        u32::try_from(compressed.len()).map_err(|_| CodecError::CompressionFailed)?;
    let mut frame = Vec::with_capacity(HEADER_BYTES + compressed.len());
    frame.extend_from_slice(&FRAME_MAGIC);
    frame.push(FRAME_VERSION);
    frame.push(CODEC_ID_ZSTD_LEVEL_3);
    frame.push(0);
    frame.push(0);
    frame.extend_from_slice(&(records.len() as u32).to_le_bytes());
    frame.extend_from_slice(&uncompressed_len.to_le_bytes());
    frame.extend_from_slice(&compressed_len.to_le_bytes());
    frame.extend_from_slice(&checksum);
    frame.extend_from_slice(&compressed);
    Ok(frame)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Decodes and verifies one bounded block with streamed, bounded decompression.
pub fn decode_block(bytes: &[u8]) -> Result<DecodedBlock, CodecError> {
    if bytes.is_empty() {
        return Err(CodecError::EmptyBlock);
    }
    if bytes.len() < HEADER_BYTES {
        return Err(CodecError::Truncated);
    }
    if bytes[..FRAME_MAGIC.len()] != FRAME_MAGIC {
        return Err(CodecError::InvalidMagic);
    }
    let frame_version = bytes[OFF_VERSION];
    if frame_version != FRAME_VERSION {
        return Err(CodecError::UnsupportedVersion(frame_version));
    }
    let codec_id = bytes[OFF_CODEC];
    if codec_id != CODEC_ID_ZSTD_LEVEL_3 {
        return Err(CodecError::UnsupportedCodec(codec_id));
    }
    let flags = bytes[OFF_FLAGS];
    if flags != 0 {
        return Err(CodecError::UnsupportedFlags(flags));
    }
    if bytes[OFF_RESERVED] != 0 {
        return Err(CodecError::InvalidReserved);
    }

    // Validate every declared bound before allocating any payload or record buffer.
    let record_count = read_u32_le(bytes, OFF_RECORD_COUNT);
    if record_count == 0 || record_count as usize > MAX_BLOCK_RECORDS {
        return Err(CodecError::InvalidRecordCount(record_count));
    }
    let uncompressed_len_u32 = read_u32_le(bytes, OFF_UNCOMPRESSED_LEN);
    if uncompressed_len_u32 == 0 || uncompressed_len_u32 as usize > MAX_BLOCK_UNCOMPRESSED_BYTES {
        return Err(CodecError::InvalidUncompressedLength(uncompressed_len_u32));
    }
    let compressed_len_u32 = read_u32_le(bytes, OFF_COMPRESSED_LEN);
    if compressed_len_u32 == 0 || compressed_len_u32 as usize > MAX_BLOCK_COMPRESSED_BYTES {
        return Err(CodecError::InvalidCompressedLength(compressed_len_u32));
    }
    let uncompressed_len = uncompressed_len_u32 as usize;
    let compressed_len = compressed_len_u32 as usize;
    let expected_len = HEADER_BYTES
        .checked_add(compressed_len)
        .ok_or(CodecError::Truncated)?;
    if bytes.len() < expected_len {
        return Err(CodecError::Truncated);
    }
    if bytes.len() > expected_len {
        return Err(CodecError::TrailingData);
    }
    let checksum: [u8; 32] = bytes[OFF_CHECKSUM..OFF_CHECKSUM + 32]
        .try_into()
        .map_err(|_| CodecError::Truncated)?;
    let compressed = &bytes[HEADER_BYTES..expected_len];
    let payload = decompress_bounded(compressed, uncompressed_len)?;
    let actual_checksum: [u8; 32] = Sha256::digest(&payload).into();
    if actual_checksum != checksum {
        return Err(CodecError::ChecksumMismatch);
    }
    let records = parse_records(&payload, record_count as usize)?;
    Ok(DecodedBlock {
        frame_version,
        codec_id,
        record_count: record_count as usize,
        records,
        uncompressed_len,
        compressed_len,
        checksum,
    })
}

/// Rejects legacy Zstd magic and oversized/truncated standard frame headers in
/// Rust before invoking the C decoder or allocating its window.
///
/// `zstd` is built with `default-features = false` (no legacy support), and the
/// decoder also sets `window_log_max(18)` as defense in depth. This check makes
/// the bound explicit before any C heap allocation: standard frames may declare
/// at most `MAX_ZSTD_WINDOW_BYTES` (256 KiB) through either the window
/// descriptor or a single-segment content size.
fn validate_zstd_frame_header(compressed: &[u8]) -> Result<(), CodecError> {
    if compressed.len() < 4 {
        return Err(CodecError::CorruptPayload);
    }
    let magic = &compressed[..4];
    if LEGACY_ZSTD_MAGICS.iter().any(|legacy| magic == legacy) {
        return Err(CodecError::LegacyZstdUnsupported);
    }
    if magic != ZSTD_MAGIC {
        return Err(CodecError::CorruptPayload);
    }
    if compressed.len() < 5 {
        return Err(CodecError::CorruptPayload);
    }
    let descriptor = compressed[4];
    if descriptor & 0x08 != 0 {
        return Err(CodecError::CorruptPayload);
    }
    let dictionary_id_flag = descriptor & 0x03;
    let single_segment = (descriptor & 0x20) != 0;
    let content_size_flag = descriptor >> 6;
    let mut offset = 5usize;
    if !single_segment {
        let window_descriptor = *compressed.get(offset).ok_or(CodecError::CorruptPayload)?;
        offset += 1;
        let exponent = u32::from(window_descriptor >> 3) + 10;
        let base = 1u64
            .checked_shl(exponent)
            .ok_or(CodecError::CorruptPayload)?;
        let window_size = base + (base >> 3) * u64::from(window_descriptor & 7);
        if window_size > MAX_ZSTD_WINDOW_BYTES as u64 {
            return Err(CodecError::ZstdWindowTooLarge {
                window_size,
                limit: MAX_ZSTD_WINDOW_BYTES as u64,
            });
        }
    }
    let dictionary_id_bytes = match dictionary_id_flag {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    offset = offset
        .checked_add(dictionary_id_bytes)
        .ok_or(CodecError::CorruptPayload)?;
    if offset > compressed.len() {
        return Err(CodecError::CorruptPayload);
    }
    let content_size_bytes = match content_size_flag {
        0 => usize::from(single_segment),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let header_end = offset
        .checked_add(content_size_bytes)
        .ok_or(CodecError::CorruptPayload)?;
    if header_end > compressed.len() {
        return Err(CodecError::CorruptPayload);
    }
    if single_segment {
        let frame_content_size = match content_size_bytes {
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
                    .map_err(|_| CodecError::CorruptPayload)?,
            ),
            _ => return Err(CodecError::CorruptPayload),
        };
        if frame_content_size > MAX_ZSTD_WINDOW_BYTES as u64 {
            return Err(CodecError::ZstdWindowTooLarge {
                window_size: frame_content_size,
                limit: MAX_ZSTD_WINDOW_BYTES as u64,
            });
        }
    }
    Ok(())
}

fn decompress_bounded(compressed: &[u8], declared_len: usize) -> Result<Vec<u8>, CodecError> {
    validate_zstd_frame_header(compressed)?;
    let mut decoder = zstd::stream::read::Decoder::with_buffer(compressed)
        .map_err(|_| CodecError::CorruptPayload)?
        .single_frame();
    decoder
        .window_log_max(ZSTD_WINDOW_LOG_MAX)
        .map_err(|_| CodecError::CorruptPayload)?;
    let mut output = Vec::with_capacity(declared_len);
    let mut chunk = [0u8; DECOMPRESS_STACK_SCRATCH_BYTES];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                if output.len().saturating_add(read) > declared_len {
                    return Err(CodecError::ExpansionExceedsDeclared);
                }
                output.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(CodecError::CorruptPayload),
        }
    }
    decoder
        .finish_frame()
        .map_err(|_| CodecError::CorruptPayload)?;
    let remaining: &[u8] = decoder.into_inner();
    if !remaining.is_empty() {
        return Err(CodecError::TrailingData);
    }
    if output.len() != declared_len {
        return Err(CodecError::DeclaredLengthMismatch);
    }
    Ok(output)
}

fn parse_records(payload: &[u8], record_count: usize) -> Result<Vec<Vec<u8>>, CodecError> {
    let mut records = Vec::with_capacity(record_count);
    let mut offset = 0usize;
    for _ in 0..record_count {
        if payload.len().saturating_sub(offset) < RECORD_LEN_BYTES {
            return Err(CodecError::InvalidRecordFraming);
        }
        let record_len = read_u32_le(payload, offset) as usize;
        offset += RECORD_LEN_BYTES;
        if record_len > payload.len().saturating_sub(offset) {
            return Err(CodecError::InvalidRecordFraming);
        }
        let end = offset
            .checked_add(record_len)
            .ok_or(CodecError::InvalidRecordFraming)?;
        records.push(payload[offset..end].to_vec());
        offset = end;
    }
    if offset != payload.len() {
        return Err(CodecError::InvalidRecordFraming);
    }
    Ok(records)
}

/// Classifies a batch into bounded blocks and individually oversized hot-path records.
pub fn encode_batch<R: AsRef<[u8]>>(records: &[R]) -> Result<EncodedBatch, CodecError> {
    if records.is_empty() {
        return Err(CodecError::EmptyBlock);
    }
    let mut blocks = Vec::new();
    let mut oversized = Vec::new();
    let mut current: Vec<&[u8]> = Vec::with_capacity(MAX_BLOCK_RECORDS.min(records.len()));
    let mut current_bytes = 0usize;
    let mut archived_record_count = 0usize;
    for (index, record) in records.iter().enumerate() {
        let bytes = record.as_ref();
        let framed_len = match checked_framed_len(bytes.len()) {
            Some(framed_len) if framed_len <= MAX_BLOCK_UNCOMPRESSED_BYTES => framed_len,
            _ => {
                oversized.push(OversizedRecord {
                    index,
                    len: bytes.len(),
                    framed_len: bytes.len().saturating_add(RECORD_LEN_BYTES),
                });
                continue;
            }
        };
        let count_full = current.len() == MAX_BLOCK_RECORDS;
        let bytes_full = current_bytes
            .checked_add(framed_len)
            .is_none_or(|total| total > MAX_BLOCK_UNCOMPRESSED_BYTES);
        if !current.is_empty() && (count_full || bytes_full) {
            blocks.push(encode_block(&current)?);
            archived_record_count += current.len();
            current.clear();
            current_bytes = 0;
        }
        current.push(bytes);
        current_bytes += framed_len;
    }
    if !current.is_empty() {
        blocks.push(encode_block(&current)?);
        archived_record_count += current.len();
    }
    Ok(EncodedBatch {
        blocks,
        archived_record_count,
        oversized,
    })
}
