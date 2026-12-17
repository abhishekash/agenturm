//! Contract and adversarial tests for the D01 bounded versioned Zstd block codec.

use agenturm_store::evidence_codec::{
    CODEC_ID_ZSTD_LEVEL_3, CodecError, EncodedBatch, FRAME_VERSION, HEADER_BYTES,
    MAX_BLOCK_COMPRESSED_BYTES, MAX_BLOCK_FRAME_BYTES, MAX_BLOCK_RECORDS,
    MAX_BLOCK_UNCOMPRESSED_BYTES, MAX_RECORD_BYTES, OversizedRecord, decode_block, encode_batch,
    encode_block, record_fits_block,
};
use sha2::{Digest, Sha256};

const OFF_VERSION: usize = 8;
const OFF_CODEC: usize = 9;
const OFF_FLAGS: usize = 10;
const OFF_RESERVED: usize = 11;
const OFF_RECORD_COUNT: usize = 12;
const OFF_UNCOMPRESSED_LEN: usize = 16;
const OFF_COMPRESSED_LEN: usize = 20;
const OFF_CHECKSUM: usize = 24;

fn deterministic_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state >> 24) as u8);
    }
    out
}

fn incompressible_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 0u64;
    while out.len() < len {
        let mut digest = Sha256::new();
        digest.update(b"agenturm-v2-d01-entropy");
        digest.update(seed.to_le_bytes());
        digest.update(counter.to_le_bytes());
        out.extend_from_slice(&digest.finalize());
        counter += 1;
    }
    out.truncate(len);
    out
}

fn pattern_bytes(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 23) as u8))
        .collect()
}

fn read_u32(frame: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(frame[offset..offset + 4].try_into().unwrap())
}

fn write_u32(frame: &mut [u8], offset: usize, value: u32) {
    frame[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn raw_frame(
    record_count: u32,
    uncompressed_len: u32,
    compressed: &[u8],
    checksum: [u8; 32],
) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER_BYTES + compressed.len());
    frame.extend_from_slice(b"AGURMBLK");
    frame.push(FRAME_VERSION);
    frame.push(CODEC_ID_ZSTD_LEVEL_3);
    frame.push(0);
    frame.push(0);
    frame.extend_from_slice(&record_count.to_le_bytes());
    frame.extend_from_slice(&uncompressed_len.to_le_bytes());
    frame.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    frame.extend_from_slice(&checksum);
    frame.extend_from_slice(compressed);
    frame
}

fn checksum(payload: &[u8]) -> [u8; 32] {
    Sha256::digest(payload).into()
}

#[test]
fn v2_d01_roundtrip() {
    // Exact 128-record boundary with varied binary records, including NUL bytes.
    let records: Vec<Vec<u8>> = (0..MAX_BLOCK_RECORDS)
        .map(|index| {
            let len = (index * 7 + 3) % 211 + 1;
            let mut record = deterministic_bytes(index as u64 + 1, len);
            record[0] = 0;
            record[len - 1] = 0xff;
            record
        })
        .collect();
    let refs: Vec<&[u8]> = records.iter().map(Vec::as_slice).collect();
    let payload_len: usize = records.iter().map(|record| 4 + record.len()).sum();
    assert!(payload_len <= MAX_BLOCK_UNCOMPRESSED_BYTES);
    let block = encode_block(&refs).expect("encode 128-record block");
    assert_eq!(&block[..8], b"AGURMBLK");
    assert_eq!(block[OFF_VERSION], FRAME_VERSION);
    assert_eq!(block[OFF_CODEC], CODEC_ID_ZSTD_LEVEL_3);
    assert_eq!(block[OFF_FLAGS], 0);
    assert_eq!(block[OFF_RESERVED], 0);
    assert_eq!(
        read_u32(&block, OFF_RECORD_COUNT) as usize,
        MAX_BLOCK_RECORDS
    );
    assert_eq!(read_u32(&block, OFF_UNCOMPRESSED_LEN) as usize, payload_len);
    assert_eq!(
        HEADER_BYTES + read_u32(&block, OFF_COMPRESSED_LEN) as usize,
        block.len()
    );
    assert_eq!(
        block[OFF_CHECKSUM..OFF_CHECKSUM + 32],
        checksum_of_payload(&records)
    );
    assert_eq!(
        encode_block(&refs).expect("encode again"),
        block,
        "encoding must be deterministic"
    );
    let decoded = decode_block(&block).expect("decode 128-record block");
    assert_eq!(decoded.frame_version, FRAME_VERSION);
    assert_eq!(decoded.codec_id, CODEC_ID_ZSTD_LEVEL_3);
    assert_eq!(decoded.record_count, MAX_BLOCK_RECORDS);
    assert_eq!(decoded.uncompressed_len, payload_len);
    assert_eq!(decoded.records, records);

    // Exact 256 KiB uncompressed boundary: 128 * (4 + 2044) == 262144 bytes.
    assert_eq!(MAX_BLOCK_RECORDS * (4 + 2044), MAX_BLOCK_UNCOMPRESSED_BYTES);
    let boundary: Vec<Vec<u8>> = (0..MAX_BLOCK_RECORDS)
        .map(|index| pattern_bytes(index as u8, 2044))
        .collect();
    let refs: Vec<&[u8]> = boundary.iter().map(Vec::as_slice).collect();
    let block = encode_block(&refs).expect("encode exact 256 KiB boundary");
    assert_eq!(
        read_u32(&block, OFF_RECORD_COUNT) as usize,
        MAX_BLOCK_RECORDS
    );
    assert_eq!(
        read_u32(&block, OFF_UNCOMPRESSED_LEN) as usize,
        MAX_BLOCK_UNCOMPRESSED_BYTES
    );
    assert!(block.len() <= MAX_BLOCK_FRAME_BYTES);
    let decoded = decode_block(&block).expect("decode exact 256 KiB boundary");
    assert_eq!(decoded.record_count, MAX_BLOCK_RECORDS);
    assert_eq!(decoded.uncompressed_len, MAX_BLOCK_UNCOMPRESSED_BYTES);
    assert_eq!(decoded.records, boundary);
    assert_eq!(encode_block(&refs).expect("encode again"), block);

    // Exact single-record boundary: 4 + 262140 == 262144 bytes.
    assert_eq!(MAX_RECORD_BYTES, MAX_BLOCK_UNCOMPRESSED_BYTES - 4);
    let max_record = pattern_bytes(0x5a, MAX_RECORD_BYTES);
    let refs = [max_record.as_slice()];
    let block = encode_block(&refs).expect("encode max single record");
    let decoded = decode_block(&block).expect("decode max single record");
    assert_eq!(decoded.uncompressed_len, MAX_BLOCK_UNCOMPRESSED_BYTES);
    assert_eq!(decoded.records, vec![max_record]);

    // Negative boundary controls: 129 records and 256 KiB + 1 uncompressed bytes fail.
    let too_many: Vec<Vec<u8>> = (0..=MAX_BLOCK_RECORDS).map(|_| vec![1u8; 4]).collect();
    let refs: Vec<&[u8]> = too_many.iter().map(Vec::as_slice).collect();
    assert_eq!(
        encode_block(&refs),
        Err(CodecError::TooManyRecords {
            count: MAX_BLOCK_RECORDS + 1,
            limit: MAX_BLOCK_RECORDS,
        })
    );
    let oversized = vec![0u8; MAX_RECORD_BYTES + 1];
    let refs = [oversized.as_slice()];
    assert!(matches!(
        encode_block(&refs),
        Err(CodecError::BlockTooLarge {
            bytes,
            limit
        }) if bytes == MAX_BLOCK_UNCOMPRESSED_BYTES + 1 && limit == MAX_BLOCK_UNCOMPRESSED_BYTES
    ));
}

fn checksum_of_payload(records: &[Vec<u8>]) -> [u8; 32] {
    let mut payload = Vec::new();
    for record in records {
        payload.extend_from_slice(&(record.len() as u32).to_le_bytes());
        payload.extend_from_slice(record);
    }
    checksum(&payload)
}

#[test]
fn v2_d01_invalid() {
    let records = vec![b"alpha".to_vec(), b"beta\0gamma".to_vec()];
    let block = encode_block(&records).expect("baseline encode");
    assert_eq!(
        decode_block(&block).expect("baseline decode").records,
        records,
        "positive control"
    );

    // Empty input and empty encode are rejected.
    assert_eq!(decode_block(&[]), Err(CodecError::EmptyBlock));
    assert_eq!(encode_block::<Vec<u8>>(&[]), Err(CodecError::EmptyBlock));

    // Truncated header or payload is rejected at every prefix boundary.
    for prefix in [1, 7, 8, HEADER_BYTES - 1, HEADER_BYTES, block.len() - 1] {
        assert_eq!(
            decode_block(&block[..prefix]),
            Err(CodecError::Truncated),
            "prefix {prefix} must be rejected as truncated"
        );
    }

    // Corrupt payload bytes are rejected either by Zstd or by the SHA-256 checksum.
    let mut corrupt_payload = block.clone();
    let last = corrupt_payload.len() - 1;
    corrupt_payload[last] ^= 0xff;
    assert!(matches!(
        decode_block(&corrupt_payload),
        Err(CodecError::CorruptPayload | CodecError::ChecksumMismatch)
    ));

    // Corrupt stored checksum is rejected.
    let mut bad_checksum = block.clone();
    bad_checksum[OFF_CHECKSUM] ^= 0x01;
    assert_eq!(
        decode_block(&bad_checksum),
        Err(CodecError::ChecksumMismatch)
    );

    // Trailing data after the complete frame is rejected.
    let mut trailing = block.clone();
    trailing.push(0);
    assert_eq!(decode_block(&trailing), Err(CodecError::TrailingData));

    // Trailing data inside the declared compressed payload is rejected too.
    let compressed = &block[HEADER_BYTES..];
    let mut inner_trailing = block[..HEADER_BYTES].to_vec();
    write_u32(
        &mut inner_trailing,
        OFF_COMPRESSED_LEN,
        (compressed.len() + 1) as u32,
    );
    inner_trailing.extend_from_slice(compressed);
    inner_trailing.push(0);
    assert_eq!(decode_block(&inner_trailing), Err(CodecError::TrailingData));

    // Truncation inside the Zstd compressed stream with an adjusted outer
    // compressed_len is rejected by the decoder instead of being mistaken for
    // a complete payload.
    let mut inner_truncated = block.clone();
    inner_truncated.pop();
    let truncated_compressed_len = inner_truncated.len() - HEADER_BYTES;
    write_u32(
        &mut inner_truncated,
        OFF_COMPRESSED_LEN,
        truncated_compressed_len as u32,
    );
    assert_eq!(
        decode_block(&inner_truncated),
        Err(CodecError::CorruptPayload)
    );

    // Unknown magic, version, codec, flags and reserved byte are rejected.
    let mut bad_magic = block.clone();
    bad_magic[0] ^= 0x01;
    assert_eq!(decode_block(&bad_magic), Err(CodecError::InvalidMagic));

    let mut unknown_version = block.clone();
    unknown_version[OFF_VERSION] = FRAME_VERSION + 1;
    assert_eq!(
        decode_block(&unknown_version),
        Err(CodecError::UnsupportedVersion(FRAME_VERSION + 1))
    );

    let mut unknown_codec = block.clone();
    unknown_codec[OFF_CODEC] = 99;
    assert_eq!(
        decode_block(&unknown_codec),
        Err(CodecError::UnsupportedCodec(99))
    );

    let mut unknown_flags = block.clone();
    unknown_flags[OFF_FLAGS] = 1;
    assert_eq!(
        decode_block(&unknown_flags),
        Err(CodecError::UnsupportedFlags(1))
    );

    let mut reserved = block.clone();
    reserved[OFF_RESERVED] = 1;
    assert_eq!(decode_block(&reserved), Err(CodecError::InvalidReserved));

    // Declared count and lengths are validated before allocation/decompression.
    for count in [0u32, MAX_BLOCK_RECORDS as u32 + 1, u32::MAX] {
        let mut frame = block.clone();
        write_u32(&mut frame, OFF_RECORD_COUNT, count);
        assert_eq!(
            decode_block(&frame),
            Err(CodecError::InvalidRecordCount(count))
        );
    }
    for len in [0u32, MAX_BLOCK_UNCOMPRESSED_BYTES as u32 + 1, u32::MAX] {
        let mut frame = block.clone();
        write_u32(&mut frame, OFF_UNCOMPRESSED_LEN, len);
        assert_eq!(
            decode_block(&frame),
            Err(CodecError::InvalidUncompressedLength(len))
        );
    }
    for len in [0u32, MAX_BLOCK_COMPRESSED_BYTES as u32 + 1, u32::MAX] {
        let mut frame = block.clone();
        write_u32(&mut frame, OFF_COMPRESSED_LEN, len);
        assert_eq!(
            decode_block(&frame),
            Err(CodecError::InvalidCompressedLength(len))
        );
    }

    // Valid header count that disagrees with the uncompressed record stream fails framing.
    let mut wrong_count = block.clone();
    write_u32(&mut wrong_count, OFF_RECORD_COUNT, 3);
    assert_eq!(
        decode_block(&wrong_count),
        Err(CodecError::InvalidRecordFraming)
    );

    // Declared uncompressed length smaller than the expanded stream is rejected.
    let uncompressed_len = read_u32(&block, OFF_UNCOMPRESSED_LEN);
    let mut undersized = block.clone();
    write_u32(&mut undersized, OFF_UNCOMPRESSED_LEN, uncompressed_len - 1);
    assert_eq!(
        decode_block(&undersized),
        Err(CodecError::ExpansionExceedsDeclared)
    );

    // Uncompressed payload with a truncated record or trailing bytes after the declared records fails.
    let mut trailing_record_payload = Vec::new();
    trailing_record_payload.extend_from_slice(&5u32.to_le_bytes());
    trailing_record_payload.extend_from_slice(b"alpha");
    trailing_record_payload.push(0xaa);
    let compressed = zstd::bulk::compress(&trailing_record_payload, 3).expect("test compress");
    let frame = raw_frame(
        1,
        trailing_record_payload.len() as u32,
        &compressed,
        checksum(&trailing_record_payload),
    );
    assert_eq!(decode_block(&frame), Err(CodecError::InvalidRecordFraming));

    let mut short_record_payload = Vec::new();
    short_record_payload.extend_from_slice(&10u32.to_le_bytes());
    short_record_payload.extend_from_slice(b"abc");
    let compressed = zstd::bulk::compress(&short_record_payload, 3).expect("test compress");
    let frame = raw_frame(
        1,
        short_record_payload.len() as u32,
        &compressed,
        checksum(&short_record_payload),
    );
    assert_eq!(decode_block(&frame), Err(CodecError::InvalidRecordFraming));
}

#[test]
fn v2_d01_entropy() {
    // Deterministic SHA-256 stream is effectively incompressible.
    let records = vec![
        incompressible_bytes(1, 32 * 1024),
        incompressible_bytes(2, 32 * 1024),
        incompressible_bytes(3, 32 * 1024),
    ];
    let refs: Vec<&[u8]> = records.iter().map(Vec::as_slice).collect();
    let payload_len: usize = records.iter().map(|record| 4 + record.len()).sum();
    let block = encode_block(&refs).expect("encode incompressible records");
    let compressed_len = read_u32(&block, OFF_COMPRESSED_LEN) as usize;
    assert!(
        compressed_len > payload_len,
        "incompressible payload should not shrink (compressed={compressed_len}, payload={payload_len})"
    );
    let decoded = decode_block(&block).expect("decode incompressible records");
    assert_eq!(decoded.compressed_len, compressed_len);
    assert_eq!(decoded.uncompressed_len, payload_len);
    assert_eq!(decoded.records, records);

    // Maximal 256 KiB uncompressed block of incompressible data remains lossless.
    let max_entropy = incompressible_bytes(4, MAX_RECORD_BYTES);
    let refs = [max_entropy.as_slice()];
    let block = encode_block(&refs).expect("encode max incompressible block");
    let compressed_len = read_u32(&block, OFF_COMPRESSED_LEN) as usize;
    assert!(compressed_len > MAX_BLOCK_UNCOMPRESSED_BYTES);
    assert!(compressed_len <= MAX_BLOCK_COMPRESSED_BYTES);
    let decoded = decode_block(&block).expect("decode max incompressible block");
    assert_eq!(decoded.uncompressed_len, MAX_BLOCK_UNCOMPRESSED_BYTES);
    assert_eq!(decoded.records, vec![max_entropy]);
}

#[test]
fn v2_d01_large() {
    assert!(record_fits_block(MAX_RECORD_BYTES));
    assert!(!record_fits_block(MAX_RECORD_BYTES + 1));

    let normal_a = incompressible_bytes(10, 512);
    let normal_b = incompressible_bytes(11, 700);
    let normal_c = incompressible_bytes(12, 64);
    let oversized = incompressible_bytes(13, MAX_RECORD_BYTES + 1);
    assert!(!record_fits_block(oversized.len()));

    let records = vec![
        normal_a.clone(),
        oversized.clone(),
        normal_b.clone(),
        normal_c.clone(),
    ];
    let batch: EncodedBatch = encode_batch(&records).expect("classify mixed batch");
    assert_eq!(
        batch.oversized,
        vec![OversizedRecord {
            index: 1,
            len: oversized.len(),
            framed_len: oversized.len() + 4,
        }]
    );
    assert_eq!(batch.archived_record_count, 3);
    assert!(!batch.blocks.is_empty());
    let mut recovered = Vec::new();
    for block in &batch.blocks {
        let decoded = decode_block(block).expect("decode routed block");
        assert!(decoded.record_count <= MAX_BLOCK_RECORDS);
        assert!(decoded.uncompressed_len <= MAX_BLOCK_UNCOMPRESSED_BYTES);
        recovered.extend(decoded.records);
    }
    assert_eq!(recovered, vec![normal_a, normal_b, normal_c]);
    assert_eq!(
        batch.archived_record_count + batch.oversized.len(),
        records.len(),
        "every valid observation is either archived or reported on the hot path"
    );
    let reported = batch.oversized.first().expect("oversized report");
    assert_eq!(records[reported.index], oversized);

    // A batch containing only an individually oversized valid record is routed, not failed.
    let only = vec![oversized.clone()];
    let batch = encode_batch(&only).expect("route single oversized record");
    assert!(batch.blocks.is_empty());
    assert_eq!(batch.archived_record_count, 0);
    assert_eq!(batch.oversized.len(), 1);
    assert_eq!(batch.oversized[0].index, 0);
    assert_eq!(batch.oversized[0].len, oversized.len());
    assert_eq!(only[0], oversized, "hot-path record remains intact");

    // Direct block encoding reports an oversized record instead of truncating it.
    let refs = [oversized.as_slice()];
    assert!(matches!(
        encode_block(&refs),
        Err(CodecError::BlockTooLarge { .. })
    ));

    // More than 128 normal records split deterministically into bounded blocks without loss.
    let many: Vec<Vec<u8>> = (0..=MAX_BLOCK_RECORDS)
        .map(|index| pattern_bytes(index as u8, 16))
        .collect();
    let batch = encode_batch(&many).expect("split 129 records");
    assert_eq!(batch.archived_record_count, many.len());
    assert!(batch.oversized.is_empty());
    assert_eq!(batch.blocks.len(), 2);
    let recovered: Vec<Vec<u8>> = batch
        .blocks
        .iter()
        .flat_map(|block| decode_block(block).expect("decode split block").records)
        .collect();
    assert_eq!(recovered, many);

    // Exact maximum record size still fits in one block and roundtrips.
    let max_record = incompressible_bytes(14, MAX_RECORD_BYTES);
    let batch = encode_batch(std::slice::from_ref(&max_record)).expect("route max record");
    assert!(batch.oversized.is_empty());
    assert_eq!(batch.blocks.len(), 1);
    assert_eq!(
        decode_block(&batch.blocks[0])
            .expect("decode max record")
            .records,
        vec![max_record]
    );
}
