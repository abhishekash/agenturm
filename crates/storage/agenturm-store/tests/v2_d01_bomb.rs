//! Bounded-memory adversarial tests for the D01 evidence codec.

use agenturm_store::evidence_codec::{
    CODEC_ID_ZSTD_LEVEL_3, CodecError, FRAME_VERSION, HEADER_BYTES, MAX_BLOCK_UNCOMPRESSED_BYTES,
    MAX_ZSTD_WINDOW_BYTES, ZSTD_WINDOW_LOG_MAX, decode_block, encode_block,
};
use sha2::{Digest, Sha256};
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

/// Tracks process virtual-memory high water on Linux so C-heap allocations
/// inside Zstd (which bypass the Rust global allocator) are also bounded.
#[cfg(target_os = "linux")]
fn read_vm_peak_bytes() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmPeak:") {
            let kib = rest.split_whitespace().next()?.parse::<usize>().ok()?;
            return kib.checked_mul(1024);
        }
    }
    None
}

fn assert_bounded_rejection(label: &str, frame: &[u8], expected: CodecError) {
    #[cfg(target_os = "linux")]
    let vm_peak_before = read_vm_peak_bytes();
    let (result, rust_peak) = measure_rust_alloc_peak(|| decode_block(frame));
    #[cfg(target_os = "linux")]
    let vm_peak_after = read_vm_peak_bytes();
    #[cfg(target_os = "linux")]
    let vm_peak_delta = vm_peak_before
        .zip(vm_peak_after)
        .map(|(before, after)| after.saturating_sub(before));
    #[cfg(not(target_os = "linux"))]
    let vm_peak_delta: Option<usize> = None;
    println!(
        "v2_d01_bomb {label}: peak rust allocation {rust_peak} bytes, linux VmPeak delta {vm_peak_delta:?} bytes"
    );
    assert_eq!(result, Err(expected), "{label}");
    assert!(
        rust_peak <= 64 * 1024,
        "{label} allocated too much Rust memory: {rust_peak} bytes"
    );
    if let Some(delta) = vm_peak_delta {
        assert!(
            delta <= 16 * 1024 * 1024,
            "{label} grew virtual memory peak by {delta} bytes (possible oversized C allocation)"
        );
    }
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
    let bomb_frame = raw_frame(
        1,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u32,
        &compressed,
        [0u8; 32],
    );
    #[cfg(target_os = "linux")]
    let vm_peak_before = read_vm_peak_bytes();
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&bomb_frame));
    #[cfg(target_os = "linux")]
    let vm_peak_delta = vm_peak_before
        .zip(read_vm_peak_bytes())
        .map(|(before, after)| after.saturating_sub(before));
    #[cfg(not(target_os = "linux"))]
    let vm_peak_delta: Option<usize> = None;
    println!(
        "v2_d01_bomb 16 MiB expansion (compressed {} bytes) peak rust allocation: {peak} bytes, linux VmPeak delta {vm_peak_delta:?} bytes",
        compressed.len()
    );
    assert_eq!(result, Err(CodecError::ExpansionExceedsDeclared));
    assert!(
        peak <= 1024 * 1024,
        "bounded streamed decode allocated too much: {peak} bytes"
    );
    if let Some(delta) = vm_peak_delta {
        assert!(
            delta <= 16 * 1024 * 1024,
            "bounded expansion grew virtual memory peak by {delta} bytes"
        );
    }

    // Legacy Zstd is not part of codec ID 1. The crafted v0.7 frame declares a
    // 128 MiB window and carries a raw block that would produce a valid outer
    // record if a legacy decoder were compiled in. It must be rejected at the
    // Rust magic check before any C decoder or window allocation occurs.
    let legacy_payload: &[u8] = b"\x04\x00\x00\x00D01!";
    let mut legacy_v07 = Vec::new();
    legacy_v07.extend_from_slice(&[0x27, 0xb5, 0x2f, 0xfd]); // v0.7 magic
    legacy_v07.push(0x00); // descriptor: window byte present, no dict/checksum/fcs
    legacy_v07.push(0x88); // windowLog 27 => 128 MiB
    legacy_v07.extend_from_slice(&[0x40, 0x00, legacy_payload.len() as u8]); // raw block
    legacy_v07.extend_from_slice(legacy_payload);
    legacy_v07.extend_from_slice(&[0xc0, 0x00, 0x00]); // end block
    let legacy_checksum: [u8; 32] = Sha256::digest(legacy_payload).into();
    let legacy_frame = raw_frame(1, legacy_payload.len() as u32, &legacy_v07, legacy_checksum);
    assert_bounded_rejection(
        "legacy v0.7 128 MiB window frame",
        &legacy_frame,
        CodecError::LegacyZstdUnsupported,
    );

    // Every legacy magic version is rejected deterministically.
    for magic in [
        [0xfd, 0x2f, 0xb5, 0x1e],
        [0x1e, 0xb5, 0x2f, 0xfd],
        [0x22, 0xb5, 0x2f, 0xfd],
        [0x23, 0xb5, 0x2f, 0xfd],
        [0x24, 0xb5, 0x2f, 0xfd],
        [0x25, 0xb5, 0x2f, 0xfd],
        [0x26, 0xb5, 0x2f, 0xfd],
        [0x27, 0xb5, 0x2f, 0xfd],
    ] {
        let frame = raw_frame(1, 8, &magic, [0u8; 32]);
        assert_eq!(decode_block(&frame), Err(CodecError::LegacyZstdUnsupported));
    }

    // Standard Zstd frame header declaring a 2 GiB window (window descriptor
    // 0xA8 => windowLog 31) is rejected in Rust before creating the C decoder.
    let oversized_window_payload = [
        0x28, 0xb5, 0x2f, 0xfd, // standard Zstd magic
        0x00, // no dict, no checksum, no single segment, fcs field absent
        0xa8, // windowLog 31 => 2 GiB window
        0x01, 0x00, 0x00, // empty last raw block
    ];
    let oversized_window_frame = raw_frame(
        1,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u32,
        &oversized_window_payload,
        [0u8; 32],
    );
    assert_bounded_rejection(
        "standard 2 GiB declared window",
        &oversized_window_frame,
        CodecError::ZstdWindowTooLarge {
            window_size: 1u64 << 31,
            limit: MAX_ZSTD_WINDOW_BYTES as u64,
        },
    );

    // Single-segment standard frame header whose declared content size (and thus
    // window) is 128 MiB is also rejected before C allocation.
    let single_segment_payload = [
        0x28, 0xb5, 0x2f, 0xfd, // standard Zstd magic
        0xa0, // single-segment=1, fcs flag=2 (4-byte content size)
        0x00, 0x00, 0x00, 0x08, // frame content size = 128 MiB
    ];
    let single_segment_frame = raw_frame(
        1,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u32,
        &single_segment_payload,
        [0u8; 32],
    );
    assert_bounded_rejection(
        "standard 128 MiB single-segment window",
        &single_segment_frame,
        CodecError::ZstdWindowTooLarge {
            window_size: 128 * 1024 * 1024,
            limit: MAX_ZSTD_WINDOW_BYTES as u64,
        },
    );

    // A genuine standard Zstd frame produced by the encoder with window_log 19
    // is rejected by the declared-window bound even though its outer declared
    // length fits the codec limit.
    let large_input = vec![0u8; MAX_BLOCK_UNCOMPRESSED_BYTES * 2];
    let mut large_encoder = zstd::stream::Encoder::new(Vec::new(), 3).expect("large encoder");
    large_encoder
        .window_log(ZSTD_WINDOW_LOG_MAX + 1)
        .expect("oversized window log");
    large_encoder
        .set_pledged_src_size(Some(large_input.len() as u64))
        .expect("pledged large size");
    large_encoder
        .write_all(&large_input)
        .expect("large encoder input");
    let large_compressed = large_encoder.finish().expect("large compressed frame");
    drop(large_input);
    let large_window_frame = raw_frame(
        1,
        MAX_BLOCK_UNCOMPRESSED_BYTES as u32,
        &large_compressed,
        [0u8; 32],
    );
    let (result, peak) = measure_rust_alloc_peak(|| decode_block(&large_window_frame));
    println!(
        "v2_d01_bomb standard encoder window_log 19 frame: peak rust allocation {peak} bytes, result {result:?}"
    );
    match result {
        Err(CodecError::ZstdWindowTooLarge { window_size, limit }) => {
            assert!(window_size > MAX_ZSTD_WINDOW_BYTES as u64);
            assert_eq!(limit, MAX_ZSTD_WINDOW_BYTES as u64);
        }
        other => panic!("expected ZstdWindowTooLarge, got {other:?}"),
    }
    assert!(peak <= 64 * 1024);
}
