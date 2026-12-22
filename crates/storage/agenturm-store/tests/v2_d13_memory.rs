//! D13 decode-memory proof: exact Rust allocation accounting for metadata,
//! frame validation, scratch space and sampled process peak, plus pre-decode
//! rejection of oversized frames. Test-only and synthetic; no production
//! wiring.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;
#[path = "../src/evidence_envelope.rs"]
mod evidence_envelope;
#[path = "../src/evidence_locator.rs"]
mod evidence_locator;
#[path = "../src/replay_index.rs"]
mod replay_index;
#[path = "v2_d13_support/mod.rs"]
mod support;
#[path = "../src/tiered_history.rs"]
mod tiered_history;
#[path = "../src/v2_kind.rs"]
mod v2_kind;
#[path = "../src/v5_locator_index.rs"]
mod v5_locator_index;

use agenturm_kernel::ReadSnapshot;
use evidence_codec::{
    CodecError, DECOMPRESS_STACK_SCRATCH_BYTES, HEADER_BYTES, MAX_BLOCK_FRAME_BYTES,
    MAX_BLOCK_RECORDS, MAX_BLOCK_UNCOMPRESSED_BYTES, decode_block, encode_block,
};
use rusqlite::{Connection, params};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use support::*;
use tiered_history::{
    Coverage, ResolvedCompactSnapshot, TieredHistoryQuery, TieredHistoryResult, query_v5_in,
};

const WATERMARK: i64 = 1_000;
const PROCESS_PEAK_CHILD_ENV: &str = "V2_D13_MEMORY_PROCESS_PEAK_CHILD";
const PROCESS_PEAK_CHILD_ITERATIONS: usize = 256;
const PROCESS_PEAK_MARKER: &str = "D13_MEMORY_CHILD_PEAK ";

#[derive(Debug, Clone, Copy, Default)]
struct ThreadCounters {
    current: usize,
    peak: usize,
    total: usize,
    alloc_calls: u64,
    dealloc_calls: u64,
    realloc_calls: u64,
}

thread_local! {
    static THREAD_COUNTERS: Cell<ThreadCounters> = const { Cell::new(ThreadCounters {
        current: 0,
        peak: 0,
        total: 0,
        alloc_calls: 0,
        dealloc_calls: 0,
        realloc_calls: 0,
    }) };
}

fn update_thread_counters(update: impl FnOnce(&mut ThreadCounters)) {
    let _ = THREAD_COUNTERS.try_with(|cell| {
        let mut counters = cell.get();
        update(&mut counters);
        cell.set(counters);
    });
}

fn thread_counters() -> ThreadCounters {
    THREAD_COUNTERS
        .try_with(|cell| cell.get())
        .unwrap_or_default()
}

fn record_alloc(size: usize) {
    update_thread_counters(|counters| {
        counters.current = counters.current.saturating_add(size);
        counters.total = counters.total.saturating_add(size);
        counters.alloc_calls = counters.alloc_calls.wrapping_add(1);
        counters.peak = counters.peak.max(counters.current);
    });
}

fn record_dealloc(size: usize) {
    update_thread_counters(|counters| {
        counters.dealloc_calls = counters.dealloc_calls.wrapping_add(1);
        counters.current = counters.current.saturating_sub(size);
    });
}

fn record_realloc(old_size: usize, new_size: usize) {
    update_thread_counters(|counters| {
        counters.realloc_calls = counters.realloc_calls.wrapping_add(1);
        counters.total = counters.total.saturating_add(new_size);
        if new_size >= old_size {
            counters.current = counters.current.saturating_add(new_size - old_size);
        } else {
            counters.current = counters.current.saturating_sub(old_size - new_size);
        }
        counters.peak = counters.peak.max(counters.current);
    });
}

struct TrackingAllocator;

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: delegates to the system allocator with the same layout.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: delegates to the system allocator with the same layout.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        record_dealloc(layout.size());
        // SAFETY: pointer/layout came from the system allocator.
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: pointer/layout came from the system allocator; new_size is
        // the requested replacement layout size.
        let new_pointer = unsafe { System.realloc(pointer, layout, new_size) };
        if !new_pointer.is_null() {
            record_realloc(layout.size(), new_size);
        }
        new_pointer
    }
}

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

#[derive(Debug, Clone, Copy)]
struct AllocationMeasurement {
    current_before: u64,
    current_after: u64,
    peak_delta_bytes: u64,
    retained_delta_bytes: u64,
    bytes_allocated: u64,
    alloc_calls: u64,
    dealloc_calls: u64,
    realloc_calls: u64,
}

impl AllocationMeasurement {
    fn peak_bytes(&self) -> u64 {
        self.peak_delta_bytes
    }

    fn retained_bytes(&self) -> u64 {
        self.retained_delta_bytes
    }
}

fn measure<R>(operation: impl FnOnce() -> R) -> (R, AllocationMeasurement) {
    let before = thread_counters();
    update_thread_counters(|counters| {
        counters.peak = counters.current;
    });
    let result = operation();
    let after = thread_counters();
    let measurement = AllocationMeasurement {
        current_before: before.current as u64,
        current_after: after.current as u64,
        peak_delta_bytes: after.peak.saturating_sub(before.current) as u64,
        retained_delta_bytes: after.current.saturating_sub(before.current) as u64,
        bytes_allocated: after.total.wrapping_sub(before.total) as u64,
        alloc_calls: after.alloc_calls.wrapping_sub(before.alloc_calls),
        dealloc_calls: after.dealloc_calls.wrapping_sub(before.dealloc_calls),
        realloc_calls: after.realloc_calls.wrapping_sub(before.realloc_calls),
    };
    (result, measurement)
}

fn process_memory_kib() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut rss = 0_u64;
    let mut hwm = 0_u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
        }
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
        }
    }
    (rss, hwm)
}

fn sample_peak_process_memory(frame: &[u8], iterations: usize) -> (u64, u64, u64) {
    let stop = Arc::new(AtomicBool::new(false));
    let sampler_stop = Arc::clone(&stop);
    let sampler = std::thread::spawn(move || {
        let mut max_rss = 0_u64;
        let mut max_hwm = 0_u64;
        while !sampler_stop.load(Ordering::Relaxed) {
            let (rss, hwm) = process_memory_kib();
            max_rss = max_rss.max(rss);
            max_hwm = max_hwm.max(hwm);
            std::thread::sleep(Duration::from_micros(250));
        }
        let (rss, hwm) = process_memory_kib();
        (max_rss.max(rss), max_hwm.max(hwm))
    });
    let mut decoded_records = 0_usize;
    for _ in 0..iterations {
        let decoded = decode_block(frame).expect("repeated max-block decode");
        decoded_records += decoded.records.len();
    }
    stop.store(true, Ordering::Relaxed);
    let (max_rss_kib, max_hwm_kib) = sampler.join().expect("sampler thread joins");
    (max_rss_kib, max_hwm_kib, decoded_records as u64)
}

fn random_record(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut record = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        record.push((state & 0xff) as u8);
    }
    record
}

fn max_block_frame() -> Vec<u8> {
    let max_records: Vec<Vec<u8>> = (0..MAX_BLOCK_RECORDS)
        .map(|index| random_record(2044, index as u64 + 1))
        .collect();
    encode_block(&max_records).expect("encode max-size valid block")
}

#[derive(Debug, Clone, Copy)]
struct ProcessPeakMeasurement {
    baseline_rss_kib: u64,
    baseline_hwm_kib: u64,
    sampled_peak_rss_kib: u64,
    sampled_hwm_kib: u64,
    rss_after_kib: u64,
    hwm_after_kib: u64,
    process_peak_rss_kib: u64,
    process_peak_hwm_kib: u64,
    iterations: u64,
    decoded_records: u64,
    child_heap_peak_bytes: u64,
    child_heap_retained_bytes: u64,
}

fn parse_process_peak_marker(stdout: &str) -> ProcessPeakMeasurement {
    let marker_line = stdout
        .lines()
        .find_map(|line| line.find(PROCESS_PEAK_MARKER).map(|offset| &line[offset..]))
        .expect("child process peak marker");
    let fields: std::collections::HashMap<&str, u64> = marker_line[PROCESS_PEAK_MARKER.len()..]
        .split_whitespace()
        .filter_map(|part| part.split_once('='))
        .map(|(key, value)| {
            (
                key,
                value
                    .parse::<u64>()
                    .expect("numeric child process peak field"),
            )
        })
        .collect();
    ProcessPeakMeasurement {
        baseline_rss_kib: fields["baseline_rss_kib"],
        baseline_hwm_kib: fields["baseline_hwm_kib"],
        sampled_peak_rss_kib: fields["sampled_peak_rss_kib"],
        sampled_hwm_kib: fields["sampled_hwm_kib"],
        rss_after_kib: fields["rss_after_kib"],
        hwm_after_kib: fields["hwm_after_kib"],
        process_peak_rss_kib: fields["process_peak_rss_kib"],
        process_peak_hwm_kib: fields["process_peak_hwm_kib"],
        iterations: fields["iterations"],
        decoded_records: fields["decoded_records"],
        child_heap_peak_bytes: fields["child_heap_peak_bytes"],
        child_heap_retained_bytes: fields["child_heap_retained_bytes"],
    }
}

fn measure_process_peak_in_child() -> ProcessPeakMeasurement {
    let executable = std::env::current_exe().expect("resolve D13 memory test executable");
    let output = std::process::Command::new(executable)
        .args([
            "--ignored",
            "--exact",
            "v2_d13_memory_child_process_peak_probe",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(PROCESS_PEAK_CHILD_ENV, "1")
        .output()
        .expect("spawn isolated D13 process-peak child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "isolated D13 process-peak child failed: status={} stdout={stdout} stderr={stderr}",
        output.status
    );
    parse_process_peak_marker(&stdout)
}

fn synthetic_frame(record_count: u32, uncompressed_len: u32, compressed: &[u8]) -> Vec<u8> {
    let mut frame = vec![0_u8; HEADER_BYTES + compressed.len()];
    frame[..8].copy_from_slice(b"AGURMBLK");
    frame[8] = 1;
    frame[9] = 1;
    frame[12..16].copy_from_slice(&record_count.to_le_bytes());
    frame[16..20].copy_from_slice(&uncompressed_len.to_le_bytes());
    frame[20..24].copy_from_slice(&(compressed.len() as u32).to_le_bytes());
    frame[HEADER_BYTES..].copy_from_slice(compressed);
    frame
}

fn expect_predecode_rejection(name: &'static str, bytes: &[u8]) -> CodecError {
    let (result, measurement) = measure(|| decode_block(bytes));
    let error = result.expect_err("malformed frame must be rejected");
    assert_eq!(
        measurement.alloc_calls, 0,
        "{name} must reject before allocating: {measurement:?}"
    );
    assert_eq!(
        measurement.bytes_allocated, 0,
        "{name} allocated bytes before rejection: {measurement:?}"
    );
    assert_eq!(
        measurement.peak_delta_bytes, 0,
        "{name} raised peak before rejection: {measurement:?}"
    );
    println!(
        "D13_MEMORY rejection={name} error={error:?} alloc_calls=0 bytes_allocated=0 peak_delta_bytes=0"
    );
    error
}

fn try_page_v5_at(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
) -> Result<TieredHistoryResult, tiered_history::TieredHistoryError> {
    let transaction = connection.unchecked_transaction().expect("begin V5 read");
    let snapshot = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(watermark as u64, None),
        history_watermark: watermark,
    };
    let result = query_v5_in(&transaction, query, snapshot, |_| true);
    transaction
        .commit()
        .expect("commit read-only V5 transaction");
    result
}

#[test]
fn v2_d13_memory() {
    let (rss_before_kib, hwm_before_kib) = process_memory_kib();
    let stack_scratch_bytes = DECOMPRESS_STACK_SCRATCH_BYTES as u64;
    assert!(
        stack_scratch_bytes > 0,
        "codec decompression stack scratch must be a positive explicit unit"
    );

    // Exact structural accounting units for one bounded block.
    let header_bytes = HEADER_BYTES as u64;
    let max_frame_bytes = MAX_BLOCK_FRAME_BYTES as u64;
    let max_uncompressed_bytes = MAX_BLOCK_UNCOMPRESSED_BYTES as u64;
    let max_records = MAX_BLOCK_RECORDS as u64;
    let vec_header_bytes = std::mem::size_of::<Vec<u8>>() as u64;
    let record_vec_metadata_bytes = max_records * vec_header_bytes;
    let record_framing_bytes = max_records * 4;
    let decoded_block_struct_bytes = std::mem::size_of::<evidence_codec::DecodedBlock>() as u64;
    println!(
        "D13_MEMORY units max_frame_bytes={max_frame_bytes} max_uncompressed_bytes={max_uncompressed_bytes} max_records={max_records} header_bytes={header_bytes} record_framing_bytes={record_framing_bytes} vec_header_bytes={vec_header_bytes} max_record_vec_metadata_bytes={record_vec_metadata_bytes} decoded_block_struct_bytes={decoded_block_struct_bytes} decompress_stack_scratch_bytes={stack_scratch_bytes} process_rss_before_kib={rss_before_kib} process_hwm_before_kib={hwm_before_kib}"
    );

    // Worst-case valid block: exactly MAX_BLOCK_UNCOMPRESSED_BYTES of framed
    // records (128 records x (4-byte length + 2044 random bytes)).
    let max_frame = max_block_frame();
    let (decoded_result, max_measurement) = measure(|| decode_block(&max_frame));
    let decoded = decoded_result.expect("decode max-size valid block");
    assert_eq!(decoded.record_count, MAX_BLOCK_RECORDS);
    assert_eq!(decoded.uncompressed_len, MAX_BLOCK_UNCOMPRESSED_BYTES);
    let record_copy_bytes: u64 = decoded
        .records
        .iter()
        .map(|record| record.len() as u64)
        .sum();
    assert_eq!(
        record_copy_bytes,
        max_uncompressed_bytes - record_framing_bytes
    );
    let retained_min_bytes = record_copy_bytes + record_vec_metadata_bytes;
    let peak_min_bytes = max_uncompressed_bytes + retained_min_bytes;
    assert!(
        max_measurement.retained_bytes() >= retained_min_bytes,
        "retained bytes must include record copies and Vec metadata: {max_measurement:?}"
    );
    assert!(
        max_measurement.peak_bytes() >= peak_min_bytes,
        "decode peak must include payload plus retained records metadata: {max_measurement:?}"
    );
    assert!(
        max_measurement.alloc_calls >= 1 + 1 + MAX_BLOCK_RECORDS as u64,
        "decode must account for payload, record vector, and per-record allocations: {max_measurement:?}"
    );
    assert!(
        max_measurement.peak_bytes() > max_uncompressed_bytes,
        "measured decode peak must exceed the payload-only decoded-byte counter"
    );
    println!(
        "D13_MEMORY case=max_block frame_bytes={} compressed_len={} records={} uncompressed_len={} record_copy_bytes={} metadata_min_bytes={} retained_min_bytes={} peak_min_bytes={} current_before={} current_after={} retained_delta_bytes={} peak_delta_bytes={} bytes_allocated={} alloc_calls={} dealloc_calls={} realloc_calls={}",
        max_frame.len(),
        decoded.compressed_len,
        decoded.record_count,
        decoded.uncompressed_len,
        record_copy_bytes,
        record_vec_metadata_bytes,
        retained_min_bytes,
        peak_min_bytes,
        max_measurement.current_before,
        max_measurement.current_after,
        max_measurement.retained_bytes(),
        max_measurement.peak_bytes(),
        max_measurement.bytes_allocated,
        max_measurement.alloc_calls,
        max_measurement.dealloc_calls,
        max_measurement.realloc_calls,
    );

    // Metadata-heavy case: 128 one-byte records; Vec headers and per-record
    // allocations dominate the tiny payload.
    let tiny_records: Vec<Vec<u8>> = (0..MAX_BLOCK_RECORDS)
        .map(|index| vec![index as u8])
        .collect();
    let tiny_frame = encode_block(&tiny_records).expect("encode 128 tiny records");
    let (tiny_result, tiny_measurement) = measure(|| decode_block(&tiny_frame));
    let tiny_decoded = tiny_result.expect("decode 128 tiny records");
    assert_eq!(tiny_decoded.record_count, MAX_BLOCK_RECORDS);
    assert_eq!(tiny_decoded.uncompressed_len, MAX_BLOCK_RECORDS * 5);
    let tiny_retained_min = MAX_BLOCK_RECORDS as u64 * (1 + vec_header_bytes);
    assert!(
        tiny_measurement.retained_bytes() >= tiny_retained_min,
        "tiny-record metadata must be counted: {tiny_measurement:?}"
    );
    assert!(tiny_measurement.alloc_calls >= 1 + 1 + MAX_BLOCK_RECORDS as u64);
    println!(
        "D13_MEMORY case=tiny_records frame_bytes={} records={} uncompressed_len={} metadata_min_bytes={} retained_delta_bytes={} peak_delta_bytes={} bytes_allocated={} alloc_calls={} dealloc_calls={}",
        tiny_frame.len(),
        tiny_decoded.record_count,
        tiny_decoded.uncompressed_len,
        tiny_retained_min,
        tiny_measurement.retained_bytes(),
        tiny_measurement.peak_bytes(),
        tiny_measurement.bytes_allocated,
        tiny_measurement.alloc_calls,
        tiny_measurement.dealloc_calls,
    );

    // Process peak under repeated max-block decode includes native zstd
    // workspace, allocator overhead, and sampler-thread pages that Rust's
    // global allocator cannot see directly. The probe runs in an isolated
    // child process so parallel test threads cannot perturb process-wide HWM.
    let process_peak = measure_process_peak_in_child();
    assert_eq!(
        process_peak.iterations,
        PROCESS_PEAK_CHILD_ITERATIONS as u64
    );
    assert_eq!(
        process_peak.decoded_records,
        (PROCESS_PEAK_CHILD_ITERATIONS * MAX_BLOCK_RECORDS) as u64
    );
    assert!(process_peak.process_peak_rss_kib > 0);
    assert!(
        process_peak.process_peak_hwm_kib >= process_peak.baseline_hwm_kib,
        "isolated process HWM must not fall below its baseline: {process_peak:?}"
    );
    assert!(
        process_peak.process_peak_hwm_kib >= process_peak.process_peak_rss_kib,
        "isolated process HWM must cover observed peak RSS: {process_peak:?}"
    );
    assert!(
        process_peak.process_peak_hwm_kib.saturating_mul(1024) >= max_measurement.peak_bytes(),
        "isolated process HWM must cover measured decode heap peak: {process_peak:?}"
    );
    assert!(
        process_peak.process_peak_hwm_kib.saturating_mul(1024) >= max_frame.len() as u64,
        "isolated process HWM must cover the resident max frame: {process_peak:?}"
    );
    let process_peak_hwm_kib = process_peak.process_peak_hwm_kib;
    println!(
        "D13_MEMORY process isolation=child iterations={} baseline_rss_kib={} baseline_hwm_kib={} sampled_peak_rss_kib={} sampled_hwm_kib={} rss_after_kib={} hwm_after_kib={} process_peak_rss_kib={} process_peak_hwm_kib={process_peak_hwm_kib} child_heap_peak_bytes={} child_heap_retained_bytes={} process_rss_delta_kib={} process_hwm_delta_kib={} note=process_peak_includes_native_zstd_workspace_allocator_overhead_and_sampler_stack",
        process_peak.iterations,
        process_peak.baseline_rss_kib,
        process_peak.baseline_hwm_kib,
        process_peak.sampled_peak_rss_kib,
        process_peak.sampled_hwm_kib,
        process_peak.rss_after_kib,
        process_peak.hwm_after_kib,
        process_peak.process_peak_rss_kib,
        process_peak.child_heap_peak_bytes,
        process_peak.child_heap_retained_bytes,
        process_peak
            .process_peak_rss_kib
            .saturating_sub(process_peak.baseline_rss_kib),
        process_peak_hwm_kib.saturating_sub(process_peak.baseline_hwm_kib),
    );

    // Frame validation must reject malformed or oversized inputs before any
    // allocation.
    let mut invalid_magic = max_frame.clone();
    invalid_magic[0] ^= 0xff;
    let mut unsupported_version = max_frame.clone();
    unsupported_version[8] = 9;
    let mut unsupported_codec = max_frame.clone();
    unsupported_codec[9] = 9;
    let mut unsupported_flags = max_frame.clone();
    unsupported_flags[10] = 1;
    let mut invalid_reserved = max_frame.clone();
    invalid_reserved[11] = 1;
    let mut zero_records = max_frame.clone();
    zero_records[12..16].copy_from_slice(&0_u32.to_le_bytes());
    let mut too_many_records = max_frame.clone();
    too_many_records[12..16].copy_from_slice(&129_u32.to_le_bytes());
    let mut zero_uncompressed = max_frame.clone();
    zero_uncompressed[16..20].copy_from_slice(&0_u32.to_le_bytes());
    let mut oversized_uncompressed = max_frame.clone();
    oversized_uncompressed[16..20].copy_from_slice(&262_145_u32.to_le_bytes());
    let mut zero_compressed = max_frame.clone();
    zero_compressed[20..24].copy_from_slice(&0_u32.to_le_bytes());
    let mut oversized_compressed = max_frame.clone();
    oversized_compressed[20..24].copy_from_slice(&524_289_u32.to_le_bytes());
    let mut trailing = max_frame.clone();
    trailing.push(0);
    let mut declared_longer = tiny_frame.clone();
    declared_longer.pop();

    assert!(matches!(
        expect_predecode_rejection("empty", &[]),
        CodecError::EmptyBlock
    ));
    assert!(matches!(
        expect_predecode_rejection("truncated_header", &max_frame[..HEADER_BYTES - 1]),
        CodecError::Truncated
    ));
    assert!(matches!(
        expect_predecode_rejection("invalid_magic", &invalid_magic),
        CodecError::InvalidMagic
    ));
    assert!(matches!(
        expect_predecode_rejection("unsupported_version", &unsupported_version),
        CodecError::UnsupportedVersion(9)
    ));
    assert!(matches!(
        expect_predecode_rejection("unsupported_codec", &unsupported_codec),
        CodecError::UnsupportedCodec(9)
    ));
    assert!(matches!(
        expect_predecode_rejection("unsupported_flags", &unsupported_flags),
        CodecError::UnsupportedFlags(1)
    ));
    assert!(matches!(
        expect_predecode_rejection("invalid_reserved", &invalid_reserved),
        CodecError::InvalidReserved
    ));
    assert!(matches!(
        expect_predecode_rejection("zero_records", &zero_records),
        CodecError::InvalidRecordCount(0)
    ));
    assert!(matches!(
        expect_predecode_rejection("too_many_records", &too_many_records),
        CodecError::InvalidRecordCount(129)
    ));
    assert!(matches!(
        expect_predecode_rejection("zero_uncompressed", &zero_uncompressed),
        CodecError::InvalidUncompressedLength(0)
    ));
    assert!(matches!(
        expect_predecode_rejection("oversized_uncompressed", &oversized_uncompressed),
        CodecError::InvalidUncompressedLength(262_145)
    ));
    assert!(matches!(
        expect_predecode_rejection("zero_compressed", &zero_compressed),
        CodecError::InvalidCompressedLength(0)
    ));
    assert!(matches!(
        expect_predecode_rejection("oversized_compressed", &oversized_compressed),
        CodecError::InvalidCompressedLength(524_289)
    ));
    assert!(matches!(
        expect_predecode_rejection("declared_compressed_longer_than_frame", &declared_longer),
        CodecError::Truncated
    ));
    assert!(matches!(
        expect_predecode_rejection("trailing_data", &trailing),
        CodecError::TrailingData
    ));
    let oversized_window_frame = synthetic_frame(1, 100, &[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x50]);
    let window_error = expect_predecode_rejection("zstd_window_too_large", &oversized_window_frame);
    assert!(matches!(
        window_error,
        CodecError::ZstdWindowTooLarge { .. }
    ));

    // SQLite frame-length guard must reject an oversized stored BLOB from
    // SQLite's length(frame) metadata before loading the BLOB or decoding it.
    let connection = database();
    let owners = vec![owner("harness.alpha", "session-a")];
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "memory-00",
        0,
        1,
        100,
        Some(WORKER_A),
        Some(TURN_A),
        "memory-00",
    );
    archive(&connection, &[("memory-00", 0)]);
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 locator index");
    let mut query = request(&owners, 16, None);
    query.latest_revision_only = true;
    query.budgets.max_decoded_records = 512;
    query.budgets.max_decoded_bytes = 4 * 1024 * 1024;
    query.budgets.max_block_reads = 8;
    query.budgets.max_candidate_keys = 4_096;
    query.budgets.max_locator_work_units = Some(1_000_000);
    query.budgets.max_vm_steps = Some(100_000_000);
    query.budgets.max_pager_page_acquisitions = Some(10_000_000);
    let warm = try_page_v5_at(&connection, &query, WATERMARK).expect("warm valid block read");
    assert!(matches!(warm.coverage, Coverage::Complete));
    drop(warm);

    let oversize_len = MAX_BLOCK_FRAME_BYTES + 1;
    let oversize_compressed = oversize_len - HEADER_BYTES;
    connection
        .execute_batch("PRAGMA ignore_check_constraints = ON;")
        .expect("allow synthetic oversize row");
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET compressed_len = ?1, frame = zeroblob(?2) WHERE block_id = 1",
            params![oversize_compressed as i64, oversize_len as i64],
        )
        .expect("store synthetic oversize frame");
    connection
        .execute_batch("PRAGMA ignore_check_constraints = OFF;")
        .expect("restore constraints");
    let (oversize_result, oversize_measurement) =
        measure(|| try_page_v5_at(&connection, &query, WATERMARK));
    let oversize_error = oversize_result
        .expect_err("oversize stored frame must be rejected before decode")
        .to_string();
    assert!(
        oversize_error.contains("frame BLOB length exceeds codec bounds"),
        "unexpected oversize error: {oversize_error}"
    );
    assert!(
        oversize_measurement.bytes_allocated < oversize_len as u64,
        "oversized BLOB must not be loaded: {oversize_measurement:?}"
    );
    assert!(
        oversize_measurement.peak_bytes() < oversize_len as u64,
        "oversized BLOB must not contribute to peak allocation: {oversize_measurement:?}"
    );
    println!(
        "D13_MEMORY oversize_sqlite frame_len={oversize_len} limit={MAX_BLOCK_FRAME_BYTES} error={oversize_error} bytes_allocated={} peak_delta_bytes={} alloc_calls={} (< frame_len proves length(frame) precheck avoided BLOB load)",
        oversize_measurement.bytes_allocated,
        oversize_measurement.peak_bytes(),
        oversize_measurement.alloc_calls,
    );

    // Record measured outcomes separately from approved numeric ceilings.
    let measured_peak = max_measurement.peak_bytes();
    let measured_retained = max_measurement.retained_bytes();
    let verdict = decode_memory_verdict(
        DECODE_MEMORY_APPROVAL,
        measured_peak,
        measured_retained,
        stack_scratch_bytes,
        process_peak_hwm_kib,
    );
    assert!(
        !verdict.is_pass(),
        "measured decoder allocations are not an independently reviewed ceiling"
    );
    println!(
        "D13_MEMORY_VERDICT approval=Missing approval_status={DECODE_MEMORY_APPROVAL:?} status={verdict:?} owner_approval={OWNER_APPROVAL} measured_peak_requested_bytes={measured_peak} measured_retained_requested_bytes={measured_retained} measured_stack_scratch_bytes={stack_scratch_bytes} measured_process_peak_kib={process_peak_hwm_kib} measured_bytes_allocated={} measured_alloc_calls={} decision_needed=independently_reviewed_numeric_decode_memory_ceiling_covering_rust_allocations_stack_scratch_native_zstd_workspace_sqlite_frame_and_process_peak owner_decision_needed={DECODE_MEMORY_OWNER_DECISION_REQUIRED}",
        max_measurement.bytes_allocated, max_measurement.alloc_calls,
    );
}

#[test]
fn v2_d13_decode_memory_verdict_controls() {
    let measured_peak = 512 * 1024;
    let measured_retained = 384 * 1024;
    let measured_stack_scratch = DECOMPRESS_STACK_SCRATCH_BYTES as u64;
    let measured_process_peak_kib = 8 * 1024;
    let approval = DecodeMemoryApproval::Approved {
        max_peak_requested_bytes: measured_peak,
        max_retained_requested_bytes: measured_retained,
        max_stack_scratch_bytes: measured_stack_scratch,
        max_process_peak_kib: measured_process_peak_kib,
    };
    let at_limit = decode_memory_verdict(
        approval,
        measured_peak,
        measured_retained,
        measured_stack_scratch,
        measured_process_peak_kib,
    );
    assert!(
        at_limit.is_pass(),
        "approved numeric limits must pass at the exact boundary: {at_limit:?}"
    );
    let below_limit = decode_memory_verdict(
        approval,
        measured_peak - 1,
        measured_retained - 1,
        measured_stack_scratch - 1,
        measured_process_peak_kib - 1,
    );
    assert!(
        below_limit.is_pass(),
        "approved numeric limits must pass below the boundary: {below_limit:?}"
    );
    let over_limit_cases = [
        (
            "peak_bytes",
            measured_peak + 1,
            measured_retained,
            measured_stack_scratch,
            measured_process_peak_kib,
        ),
        (
            "retained_bytes",
            measured_peak,
            measured_retained + 1,
            measured_stack_scratch,
            measured_process_peak_kib,
        ),
        (
            "stack_scratch_bytes",
            measured_peak,
            measured_retained,
            measured_stack_scratch + 1,
            measured_process_peak_kib,
        ),
        (
            "process_peak_kib",
            measured_peak,
            measured_retained,
            measured_stack_scratch,
            measured_process_peak_kib + 1,
        ),
    ];
    for (unit, peak, retained, scratch, process_peak_kib) in over_limit_cases {
        let verdict = decode_memory_verdict(approval, peak, retained, scratch, process_peak_kib);
        assert!(
            !verdict.is_pass(),
            "approved limits must block when {unit} exceeds the ceiling: {verdict:?}"
        );
    }
    let missing = decode_memory_verdict(
        DECODE_MEMORY_APPROVAL,
        measured_peak,
        measured_retained,
        measured_stack_scratch,
        measured_process_peak_kib,
    );
    assert!(
        !missing.is_pass(),
        "missing approval must remain blocked even within measured units"
    );
    assert_eq!(DECODE_MEMORY_APPROVAL, DecodeMemoryApproval::Missing);
    println!(
        "D13_MEMORY_VERDICT_CONTROLS approved_at_limit={at_limit:?} approved_below_limit={below_limit:?} over_limit_cases={} missing={missing:?} approval_status={DECODE_MEMORY_APPROVAL:?} owner_decision_needed={DECODE_MEMORY_OWNER_DECISION_REQUIRED} stack_scratch_bytes={measured_stack_scratch}",
        over_limit_cases.len()
    );
}

#[test]
#[ignore = "spawned in an isolated child process by v2_d13_memory"]
fn v2_d13_memory_child_process_peak_probe() {
    if std::env::var_os(PROCESS_PEAK_CHILD_ENV).is_none() {
        return;
    }
    let max_frame = max_block_frame();
    let (decoded_result, child_measurement) = measure(|| decode_block(&max_frame));
    let decoded = decoded_result.expect("child decode max-size valid block");
    assert_eq!(decoded.record_count, MAX_BLOCK_RECORDS);
    drop(decoded);

    let (baseline_rss_kib, baseline_hwm_kib) = process_memory_kib();
    let (sampled_peak_rss_kib, sampled_hwm_kib, decoded_records) =
        sample_peak_process_memory(&max_frame, PROCESS_PEAK_CHILD_ITERATIONS);
    let (rss_after_kib, hwm_after_kib) = process_memory_kib();
    let process_peak_rss_kib = sampled_peak_rss_kib.max(rss_after_kib);
    let process_peak_hwm_kib = sampled_hwm_kib.max(hwm_after_kib);
    assert_eq!(
        decoded_records,
        (PROCESS_PEAK_CHILD_ITERATIONS * MAX_BLOCK_RECORDS) as u64
    );
    assert!(process_peak_rss_kib > 0);
    assert!(process_peak_hwm_kib > 0);
    assert!(process_peak_hwm_kib >= baseline_hwm_kib);
    assert!(process_peak_hwm_kib >= process_peak_rss_kib);
    assert!(process_peak_hwm_kib.saturating_mul(1024) >= child_measurement.peak_bytes());
    assert!(process_peak_hwm_kib.saturating_mul(1024) >= max_frame.len() as u64);
    println!(
        "{PROCESS_PEAK_MARKER}baseline_rss_kib={baseline_rss_kib} baseline_hwm_kib={baseline_hwm_kib} sampled_peak_rss_kib={sampled_peak_rss_kib} sampled_hwm_kib={sampled_hwm_kib} rss_after_kib={rss_after_kib} hwm_after_kib={hwm_after_kib} process_peak_rss_kib={process_peak_rss_kib} process_peak_hwm_kib={process_peak_hwm_kib} iterations={PROCESS_PEAK_CHILD_ITERATIONS} decoded_records={decoded_records} child_heap_peak_bytes={} child_heap_retained_bytes={}",
        child_measurement.peak_bytes(),
        child_measurement.retained_bytes(),
    );
}
