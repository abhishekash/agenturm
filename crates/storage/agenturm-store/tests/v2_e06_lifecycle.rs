//! End-to-end E06 lifecycle tests through the real compact-store admission,
//! correction, retention and authorized-read paths. Synthetic fixtures only.

use agenturm_kernel::{
    HostPlatform, HostSample, ReadSnapshot, ReportedCost, SpanTokenUsage, TraceSpan,
    TraceSpanIdentity, TraceStatus,
};
use agenturm_store::{
    BucketZoneIdentity, CalendarTransition, CompactStore, CoverageReason, HostBucketAvailability,
    HostMetric, HostRollupQuery, ObservationBatch, ObservationIdentity, ObservationKind,
    RollupCalendar, StoredObservation, StoredScope, TimeBucket, UsageBucketAvailability,
    UsageEvidence, UsageRollupQuery, UsageScope, UsageValues,
};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const HOUR_NS: u64 = 3_600_000_000_000;
const DAY_NS: u64 = 86_400_000_000_000;
const HARNESS: &str = "harness.fixture";
const OTLP: &str = "otlp.fixture";
const HOST: &str = "host.fixture";

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = Path::new("/tmp/opencode/agenturm-e06-tests")
            .join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn db(&self) -> PathBuf {
        self.root.join("compact.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_store(label: &str) -> (CompactStore, Scratch) {
    let scratch = Scratch::new(label);
    let store = CompactStore::create_fresh_v3(scratch.db()).unwrap();
    (store, scratch)
}

fn allowed(sources: &[&str]) -> BTreeSet<agenturm_kernel::ExtensionId> {
    sources
        .iter()
        .map(|source| agenturm_kernel::ExtensionId::parse(*source).unwrap())
        .collect()
}

fn bucket(zone: &str, label: &str, start: u64, end: u64) -> TimeBucket {
    TimeBucket::new(zone, label, start, end).unwrap()
}

fn utc_bucket(label: &str, start_seconds: u64) -> TimeBucket {
    let start = start_seconds * 1_000_000_000;
    bucket("UTC", label, start, start + DAY_NS)
}

fn session_identity(session: &str) -> ObservationIdentity {
    ObservationIdentity {
        scope: StoredScope::Session,
        session_id: Some(session.into()),
        worker_id: None,
        turn_id: None,
        operation_id: None,
    }
}

fn source_identity() -> ObservationIdentity {
    ObservationIdentity {
        scope: StoredScope::Source,
        session_id: None,
        worker_id: None,
        turn_id: None,
        operation_id: None,
    }
}

fn usage_observation(
    event: &str,
    revision: u32,
    at: u64,
    session: &str,
    input: Option<u64>,
) -> StoredObservation {
    StoredObservation {
        event_id: event.into(),
        revision,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::Usage {
            input_tokens: input,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
        },
    }
}

fn credit_observation(event: &str, at: u64, session: &str) -> StoredObservation {
    StoredObservation {
        event_id: event.into(),
        revision: 0,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::CreditUsage { nanocredits: 42 },
    }
}

fn trace_anchor(at: u64, session: &str) -> StoredObservation {
    StoredObservation {
        event_id: "otlp:00000000000000000000000000000001:0000000000000001".into(),
        revision: 0,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::TraceSpan(TraceSpan {
            trace_id: "00000000000000000000000000000001".into(),
            span_id: "0000000000000001".into(),
            parent_span_id: None,
            target_source_id: Some(HARNESS.into()),
            target_operation_id: None,
            started_at_unix_ns: at.saturating_sub(1).max(1),
            status: TraceStatus::Ok,
        }),
    }
}

fn span_observation(
    _event: &str,
    at: u64,
    session: &str,
    target_source: Option<&str>,
    input: u64,
) -> StoredObservation {
    StoredObservation {
        event_id: "otlp-usage:00000000000000000000000000000001:0000000000000001".into(),
        revision: 0,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::SpanTokenUsage(SpanTokenUsage {
            span: TraceSpanIdentity {
                trace_id: "00000000000000000000000000000001".into(),
                span_id: "0000000000000001".into(),
            },
            target_source_id: target_source.map(str::to_owned),
            input_tokens: Some(input),
            output_tokens: None,
            cache_read_input_tokens: None,
            cache_write_input_tokens: None,
            reasoning_output_tokens: None,
            total_tokens: None,
        }),
    }
}

fn cost_observation(at: u64, session: &str, currency: &str, nanounits: u64) -> StoredObservation {
    StoredObservation {
        event_id: "otlp-cost:00000000000000000000000000000001:0000000000000001".into(),
        revision: 0,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::ReportedCost(ReportedCost {
            currency: currency.into(),
            nanounits,
            span: Some(TraceSpanIdentity {
                trace_id: "00000000000000000000000000000001".into(),
                span_id: "0000000000000001".into(),
            }),
            native_origin: None,
        }),
    }
}

fn host_observation(event: &str, revision: u32, at: u64, load: u64) -> StoredObservation {
    StoredObservation {
        event_id: event.into(),
        revision,
        identity: source_identity(),
        observed_at_unix_ns: at,
        kind: ObservationKind::HostSample(HostSample {
            boot_id: "12345678-1234-1234-1234-123456789abc".into(),
            hostname: Some("fixture-host".into()),
            platform: Some(HostPlatform::Linux),
            clock_ticks_per_second: Some(100),
            cpu: None,
            load_1m_milli: Some(load),
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: Some(1024),
            memory_available_bytes: Some(512),
            processes: Vec::new(),
            processes_partial: false,
        }),
    }
}

fn admit(
    store: &mut CompactStore,
    source: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    let expected = store.source_cursor(source).unwrap();
    let next = format!(
        "cursor-{}",
        store.history_identity().unwrap_or_default().len() + observations.len()
    );
    let batch = ObservationBatch::new_deterministic(
        source,
        expected,
        format!("{next}-{}", observations[0].event_id),
        observations,
    )
    .unwrap();
    store.admit_batch(&batch).unwrap();
    batch
}

fn usage_query(scope: UsageScope, buckets: Vec<TimeBucket>) -> UsageRollupQuery {
    UsageRollupQuery::new(scope, buckets[0].timezone_id().to_owned(), buckets).unwrap()
}

fn host_query(buckets: Vec<TimeBucket>) -> HostRollupQuery {
    HostRollupQuery::new(HOST, buckets[0].timezone_id().to_owned(), buckets).unwrap()
}

#[test]
fn v2_e06_boundary_midnight_and_dst_assign_each_record_once() {
    let (mut store, _scratch) = open_store("boundary");
    let spring_midnight = 1_710_046_800_000_000_000u64; // 2024-03-10 05:00 UTC
    let next_midnight = 1_710_129_600_000_000_000u64; // 2024-03-11 04:00 UTC
    let spring_previous = spring_midnight - DAY_NS;
    let calendar = RollupCalendar::new(
        "America/New_York",
        -5 * 3600,
        vec![CalendarTransition {
            at_unix_ns: 1_710_054_000_000_000_000,
            offset_seconds: -4 * 3600,
        }],
    )
    .unwrap();
    store.configure_rollup_calendar(&calendar).unwrap();

    admit(
        &mut store,
        HARNESS,
        vec![
            usage_observation(
                "before-midnight",
                0,
                spring_midnight - 1,
                "session-a",
                Some(1),
            ),
            usage_observation("at-midnight", 0, spring_midnight, "session-a", Some(2)),
        ],
    );
    let buckets = vec![
        bucket(
            "America/New_York",
            "2024-03-09",
            spring_previous,
            spring_midnight,
        ),
        bucket(
            "America/New_York",
            "2024-03-10",
            spring_midnight,
            next_midnight,
        ),
    ];
    let query = usage_query(UsageScope::new(HARNESS, None).unwrap(), buckets);
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(1)
    );
    assert_eq!(
        page.buckets[1].totals.as_ref().unwrap().combined.sums[0],
        Some(2)
    );

    let fall_calendar = RollupCalendar::new(
        "America/New_York",
        -4 * 3600,
        vec![CalendarTransition {
            at_unix_ns: 1_730_613_600_000_000_000,
            offset_seconds: -5 * 3600,
        }],
    )
    .unwrap();
    store.configure_rollup_calendar(&fall_calendar).unwrap();
    let repeated_start = 1_730_610_000_000_000_000u64; // 2024-11-03 05:00 UTC
    admit(
        &mut store,
        HOST,
        vec![
            host_observation("fold-a", 0, repeated_start + HOUR_NS / 2, 11),
            host_observation("fold-b", 0, repeated_start + HOUR_NS + HOUR_NS / 2, 22),
        ],
    );
    let first = bucket(
        "America/New_York",
        "2024-11-03T01",
        repeated_start,
        repeated_start + HOUR_NS,
    );
    let second = bucket(
        "America/New_York",
        "2024-11-03T01",
        repeated_start + HOUR_NS,
        repeated_start + 2 * HOUR_NS,
    );
    let page = store
        .query_host_rollups(
            &host_query(vec![first.clone(), second.clone()]),
            &allowed(&[HOST]),
            None,
        )
        .unwrap();
    assert_eq!(page.buckets.len(), 2);
    assert_eq!(page.buckets[0].bucket.local_label(), "2024-11-03T01");
    assert_eq!(page.buckets[1].bucket.local_label(), "2024-11-03T01");
    assert_ne!(page.buckets[0].bucket, page.buckets[1].bucket);
    assert_eq!(page.buckets[0].totals.as_ref().unwrap().sample_count, 1);
    assert_eq!(page.buckets[1].totals.as_ref().unwrap().sample_count, 1);
    let load = |read: &agenturm_store::HostBucketRead| {
        read.totals
            .as_ref()
            .unwrap()
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .clone()
    };
    assert_eq!(load(&page.buckets[0]).as_deref(), Some("11"));
    assert_eq!(load(&page.buckets[1]).as_deref(), Some("22"));
}

#[test]
fn v2_e06_dedup_native_and_linked_spans_counted_once() {
    let (mut store, _scratch) = open_store("dedup");
    let window = utc_bucket("2030-01-02", 1_893_542_400);
    let at = 1_893_542_400 * 1_000_000_000 + 10;
    let native_batch = admit(
        &mut store,
        HARNESS,
        vec![usage_observation("native-1", 0, at, "session-a", Some(10))],
    );
    admit(
        &mut store,
        OTLP,
        vec![
            trace_anchor(at + 1, "session-a"),
            span_observation("span-1", at + 1, "session-a", Some(HARNESS), 50),
            cost_observation(at + 1, "session-a", "USD", 123),
        ],
    );
    let query = usage_query(
        UsageScope::new(HARNESS, None).unwrap(),
        vec![window.clone()],
    );
    let first = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let totals = first.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.reports, 1);
    assert_eq!(totals.native.sums[0], Some(10));
    assert_eq!(totals.span.reports, 1);
    assert_eq!(totals.span.sums[0], Some(50));
    assert_eq!(totals.combined.reports, 2);
    assert_eq!(totals.combined.sums[0], Some(60));
    assert_eq!(totals.possibly_overlapping_native_reports, 1);
    assert_eq!(
        first.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::AmbiguousUsageOverlap)
    );
    assert_eq!(totals.costs.len(), 1);
    assert_eq!(totals.costs[0].currency, "USD");
    assert_eq!(totals.costs[0].nanounits, "123");
    assert_eq!(totals.costs[0].reports, 1);

    // Exact batch replay is idempotent: neither evidence layer is counted twice.
    store.admit_batch(&native_batch).unwrap();
    let replayed = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let totals = replayed.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.reports, 1);
    assert_eq!(totals.span.reports, 1);
    assert_eq!(totals.combined.reports, 2);
    assert_eq!(totals.combined.sums[0], Some(60));
}

#[test]
fn v2_e06_missing_unknown_counters_and_partial_buckets_remain_labelled() {
    let (mut store, _scratch) = open_store("missing");
    let day = utc_bucket("2030-02-01", 1_896_134_400);
    let absent = utc_bucket("2030-02-02", 1_896_220_800);
    let credit_day = utc_bucket("2030-02-03", 1_896_307_200);
    admit(
        &mut store,
        HARNESS,
        vec![
            usage_observation(
                "partial-counter",
                0,
                1_896_134_400 * 1_000_000_000 + 1,
                "session-a",
                Some(7),
            ),
            credit_observation(
                "credit-only",
                1_896_307_200 * 1_000_000_000 + 1,
                "session-a",
            ),
        ],
    );
    let scope = UsageScope::new(HARNESS, Some("session-a".into())).unwrap();
    let query = usage_query(scope, vec![day.clone(), absent.clone(), credit_day.clone()]);
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let partial = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(partial.native.sums[0], Some(7));
    assert_eq!(partial.native.known_reports[0], 1);
    assert_eq!(partial.native.sums[1], None);
    assert_eq!(partial.native.known_reports[1], 0);
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    assert_eq!(
        page.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );
    assert!(page.buckets[1].totals.is_none());
    assert_eq!(
        page.buckets[2].availability,
        UsageBucketAvailability::Partial
    );
    let credit = page.buckets[2].totals.as_ref().unwrap();
    assert_eq!(credit.native.reports, 0);
    assert_eq!(credit.combined.reports, 0);
    assert!(
        credit
            .coverage
            .partial_reasons
            .contains(&CoverageReason::CreditUsageExcluded)
    );
}

#[test]
fn v2_e06_late_corrections_recompute_affected_usage_and_host_buckets() {
    let (mut store, _scratch) = open_store("late");
    let first = utc_bucket("2030-03-01", 1_898_553_600);
    let second = utc_bucket("2030-03-02", 1_898_640_000);
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moving",
            0,
            1_898_553_600 * 1_000_000_000 + 1,
            "session-a",
            Some(5),
        )],
    );
    let pinned = store
        .query_usage_rollups(
            &usage_query(
                UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
                vec![first.clone(), second.clone()],
            ),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    let pinned_snapshot: ReadSnapshot = pinned.snapshot;
    assert_eq!(
        pinned.buckets[0].totals.as_ref().unwrap().native.sums[0],
        Some(5)
    );
    assert_eq!(
        pinned.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );

    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moving",
            1,
            1_898_640_000 * 1_000_000_000 + 1,
            "session-a",
            Some(8),
        )],
    );
    let query = usage_query(
        UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
        vec![first.clone(), second.clone()],
    );
    let current = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        current.buckets[0].totals.as_ref().unwrap().native.reports,
        0
    );
    assert_eq!(
        current.buckets[1].totals.as_ref().unwrap().native.sums[0],
        Some(8)
    );
    let historical = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), Some(pinned_snapshot))
        .unwrap();
    assert_eq!(
        historical.buckets[0].totals.as_ref().unwrap().native.sums[0],
        Some(5)
    );
    assert_eq!(
        historical.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );

    let host_first_start = (1_898_553_600 + 10 * 3_600) * 1_000_000_000;
    let host_second_start = (1_898_553_600 + 11 * 3_600) * 1_000_000_000;
    let host_first = bucket(
        "UTC",
        "2030-03-01T10",
        host_first_start,
        host_first_start + HOUR_NS,
    );
    let host_second = bucket(
        "UTC",
        "2030-03-01T11",
        host_second_start,
        host_second_start + HOUR_NS,
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-moving", 0, host_first_start + 1, 20)],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation(
            "host-moving",
            1,
            host_second_start + 1,
            30,
        )],
    );
    let host_page = store
        .query_host_rollups(
            &host_query(vec![host_first, host_second]),
            &allowed(&[HOST]),
            None,
        )
        .unwrap();
    assert_eq!(
        host_page.buckets[0].totals.as_ref().unwrap().sample_count,
        0
    );
    let moved = host_page.buckets[1].totals.as_ref().unwrap();
    assert_eq!(moved.sample_count, 1);
    assert_eq!(
        moved
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );
}

#[test]
fn v2_e06_expiry_retains_folded_totals_once_and_marks_late_corrections_unverifiable() {
    let (mut store, _scratch) = open_store("expiry");
    let usage_day = utc_bucket("2030-04-01", 1_901_232_000);
    let cutoff = 1_901_232_000 * 1_000_000_000 + 20;
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "expiring",
            0,
            1_901_232_000 * 1_000_000_000 + 10,
            "session-a",
            Some(9),
        )],
    );
    let outcome = store.prune_observations_before(cutoff).unwrap();
    assert_eq!(outcome.cutoff_unix_ns, cutoff);
    let query = usage_query(
        UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
        vec![usage_day.clone()],
    );
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.sums[0], Some(9));
    assert_eq!(totals.coverage.details_expired, 1);
    assert_eq!(totals.coverage.details_retained, 0);
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Available
    );

    // A late correction cannot be folded into an already-expired contribution:
    // the retained total survives exactly once and coverage becomes partial.
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "expiring",
            1,
            1_901_232_000 * 1_000_000_000 + 10,
            "session-a",
            Some(12),
        )],
    );
    let late = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let totals = late.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.sums[0], Some(9));
    assert_eq!(
        late.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );

    let host_start = (1_901_232_000 + 10 * 3_600) * 1_000_000_000;
    let host_window = bucket("UTC", "2030-04-01T10", host_start, host_start + HOUR_NS);
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-expiring", 0, host_start + 1, 20)],
    );
    store.prune_observations_before(host_start + 2).unwrap();
    let host_page = store
        .query_host_rollups(
            &host_query(vec![host_window.clone()]),
            &allowed(&[HOST]),
            None,
        )
        .unwrap();
    let totals = host_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.sample_count, 1);
    assert_eq!(totals.coverage.details_expired, 1);
    assert_eq!(totals.coverage.details_retained, 0);
    assert_eq!(
        host_page.buckets[0].availability,
        HostBucketAvailability::Available
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-expiring", 1, host_start + 1, 40)],
    );
    let host_late = store
        .query_host_rollups(&host_query(vec![host_window]), &allowed(&[HOST]), None)
        .unwrap();
    let totals = host_late.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.sample_count, 1);
    assert_eq!(
        totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("20")
    );
    assert_eq!(
        host_late.buckets[0].availability,
        HostBucketAvailability::Partial
    );
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
}

#[allow(dead_code)]
fn _unused_connection_probe() {
    let _ = Connection::open_in_memory();
    let _ = BucketZoneIdentity::new("UTC").unwrap();
    let _ = UsageEvidence::Native(UsageValues::new([None; 6]));
}
