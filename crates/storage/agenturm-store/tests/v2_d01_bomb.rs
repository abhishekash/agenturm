//! Bounded-memory adversarial tests for the D01 evidence codec.

#[allow(dead_code)]
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;

use evidence_codec::{
    CODEC_ID_ZSTD_LEVEL_3, CodecError, FRAME_VERSION, HEADER_BYTES, MAX_BLOCK_UNCOMPRESSED_BYTES,
    ZSTD_WINDOW_LOG_MAX, decode_block, encode_block,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TrackingAllocator;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_pointer = unsafe { System.realloc(pointer, layout, new_size) };
        if !new_pointer.is_null() {
            let old_size = layout.size();
            if new_size >= old_size {
                let delta = new_size - old_size;
                let now = CURRENT.fetch_add(delta, Ordering::SeqCst) + delta;
                PEAK.fetch_max(now, Ordering::SeqCst);
            } else {
                CURRENT.fetch_sub(old_size - new_size, Ordering::SeqCst);
            }
        }
        new_pointer
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

fn measure_rust_alloc_peak<T>(operation: impl FnOnce() -> T) -> (T, usize) {
    let baseline = CURRENT.load(Ordering::SeqCst);
    PEAK.store(baseline, Ordering::SeqCst);
    let result = operation();
    let peak = PEAK.load(Ordering::SeqCst);
    (result, peak.saturating_sub(baseline))
}

fn write_u32(frame: &mut [u8], offset: usize, value: u32) {
    frame[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn raw_frame(record_count: u32, uncompressed_len: u32, compressed: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER_BYTES + compressed.len());
    frame.extend_from_slice(b"AGURMBLK");
    frame.push(FRAME_VERSION);
    frame.push(CODEC_ID_ZSTD_LEVEL_3);
    frame.push(0);
    frame.push(0);
    frame.extend_from_slice(&record_count.to_le_bytes());
    frame.extend_from_slice(&uncompressed_len.to_le_bytes());
    frame.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    frame.extend_from_slice(&[0u8; 32]);
    frame.extend_from_slice(compressed);
    frame
}

#[test]
fn v2_d01_bomb() {
    let valid = encode_block(&[b"bounded block".as_slice()]).expect("baseline encode");
    assert_eq!(
        decode_block(&valid).expect("baseline decode").records,
        vec![b"bounded block".to_vec()],
        "positive control"
    );

    // Oversized declared uncompressed length is rejected before allocating or decompressing.
    let mut oversized_declared = valid.clone();
    write_u32(&mut oversized_declared, 16, u32::MAX);
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&oversized_declared));
    println!("v2_d01_bomb oversized declared length peak rust allocation: {peak} bytes");
    assert_eq!(result, Err(CodecError::InvalidUncompressedLength(u32::MAX)));
    assert!(
        peak <= 64 * 1024,
        "declared length rejection allocated too much: {peak} bytes"
    );

    let mut just_over_limit = valid.clone();
    write_u32(
        &mut just_over_limit,
        16,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u32 + 1,
    );
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&just_over_limit));
    println!("v2_d01_bomb 256 KiB + 1 declared peak rust allocation: {peak} bytes");
    assert_eq!(
        result,
        Err(CodecError::InvalidUncompressedLength(
            MAX_BLOCK_UNCOMPRESSED_BYTES as u32 + 1
        ))
    );
    assert!(peak <= 64 * 1024);

    // Oversized declared record count is rejected before allocation.
    let mut oversized_count = valid.clone();
    write_u32(&mut oversized_count, 12, u32::MAX);
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&oversized_count));
    println!("v2_d01_bomb oversized record count peak rust allocation: {peak} bytes");
    assert_eq!(result, Err(CodecError::InvalidRecordCount(u32::MAX)));
    assert!(peak <= 64 * 1024);

    // A tiny Zstd frame that expands to 16 MiB must be rejected after bounded streaming,
    // never allocating or buffering the full expansion.
    const BOMB_BYTES: usize = 16 * 1024 * 1024;
    let zeros = vec![0u8; BOMB_BYTES];
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), 3).expect("bomb encoder");
    encoder
        .window_log(ZSTD_WINDOW_LOG_MAX)
        .expect("bounded window log");
    encoder.include_checksum(false).expect("checksum flag");
    encoder
        .set_pledged_src_size(Some(BOMB_BYTES as u64))
        .expect("pledged size");
    encoder.write_all(&zeros).expect("bomb input");
    let compressed = encoder.finish().expect("bomb frame");
    drop(zeros);
    assert!(
        compressed.len() < 64 * 1024,
        "bomb payload should be small: {}",
        compressed.len()
    );
    let bomb_frame = raw_frame(1, MAX_BLOCK_UNCOMPRESSED_BYTES as u32, &compressed);
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&bomb_frame));
    println!(
        "v2_d01_bomb 16 MiB expansion (compressed {} bytes) peak rust allocation: {peak} bytes",
        compressed.len()
    );
    assert_eq!(result, Err(CodecError::ExpansionExceedsDeclared));
    assert!(
        peak <= 1024 * 1024,
        "bounded streamed decode allocated too much: {peak} bytes"
    );
}
