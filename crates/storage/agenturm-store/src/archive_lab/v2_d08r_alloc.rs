//! Test-only Rust allocation tracker for D08R candidate decode-memory evidence.
//!
//! This mirrors the D13 integration-test allocator so candidate-bound decode
//! measurements record the same thread-local peak/retained allocation units.
//! It is compiled only with the crate's unit tests and is not production wiring.

#![allow(dead_code)]
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ThreadCounters {
    pub(crate) current: usize,
    pub(crate) peak: usize,
    pub(crate) total: usize,
    pub(crate) alloc_calls: u64,
    pub(crate) dealloc_calls: u64,
    pub(crate) realloc_calls: u64,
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

pub(crate) fn thread_counters() -> ThreadCounters {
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
pub(crate) struct AllocationMeasurement {
    pub(crate) current_before: u64,
    pub(crate) current_after: u64,
    pub(crate) peak_delta_bytes: u64,
    pub(crate) retained_delta_bytes: u64,
    pub(crate) bytes_allocated: u64,
    pub(crate) alloc_calls: u64,
    pub(crate) dealloc_calls: u64,
    pub(crate) realloc_calls: u64,
}

pub(crate) fn measure<R>(operation: impl FnOnce() -> R) -> (R, AllocationMeasurement) {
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

pub(crate) fn process_memory_kib() -> (u64, u64) {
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
