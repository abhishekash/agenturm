//! End-to-end E06 lifecycle tests through the real compact-store admission,
//! correction, retention and authorized-read paths. Synthetic fixtures only.

use agenturm_kernel::{
    HostPlatform, HostSample, ObservationQuery, ReadSnapshot, ReportedCost, SpanTokenUsage,
    TraceSpan, TraceSpanIdentity, TraceStatus,
};
use agenturm_store::{
    CalendarTransition, CompactCapability, CompactStore, CoverageReason, HostBucketAvailability,
    HostMetric, HostRollupQuery, ObservationBatch, ObservationIdentity, ObservationKind,
    RollupCalendar, StoreError, StoredObservation, StoredScope, TimeBucket,
    UsageBucketAvailability, UsageRollupQuery, UsageScope,
};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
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
        let root = std::env::temp_dir()
            .join("agenturm-e06-tests")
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
    let mut store = CompactStore::create_fresh_v3(scratch.db()).unwrap();
    store
        .enable_unadvertised_rollup_lifecycle_for_test()
        .unwrap();
    store
        .configure_rollup_calendar(&RollupCalendar::utc())
        .unwrap();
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
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: Vec::new(),
            processes_partial: false,
        }),
    }
}

fn build_batch(
    store: &CompactStore,
    source: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    let expected = store.source_cursor(source).unwrap();
    let next = format!(
        "cursor-{}",
        store.history_identity().unwrap_or_default().len() + observations.len()
    );
    ObservationBatch::new_deterministic(
        source,
        expected,
        format!("{next}-{}", observations[0].event_id),
        observations,
    )
    .unwrap()
}

fn admit(
    store: &mut CompactStore,
    source: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    let batch = build_batch(store, source, observations);
    store.admit_batch(&batch).unwrap();
    batch
}

fn try_admit(
    store: &mut CompactStore,
    source: &str,
    observations: Vec<StoredObservation>,
) -> Result<ObservationBatch, StoreError> {
    let batch = build_batch(store, source, observations);
    store.admit_batch(&batch)?;
    Ok(batch)
}

fn raw(scratch: &Scratch) -> Connection {
    Connection::open(scratch.db()).unwrap()
}

fn scalar_i64(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn table_exists(connection: &Connection, table: &str) -> bool {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
}

fn usage_locator_key(source: &str, event: &str) -> String {
    format!("e06.usage_rollup_locator:{}:{source}:{event}", source.len())
}

fn host_locator_key(source: &str, event: &str) -> String {
    format!("e06.host_rollup_locator:{}:{source}:{event}", source.len())
}

fn usage_locator_json(
    source: &str,
    event: &str,
    revision: u32,
    targets: &[(UsageScope, TimeBucket)],
) -> String {
    let entries = targets
        .iter()
        .map(|(scope, bucket)| {
            serde_json::json!([
                {"source_id": scope.source_id, "session_id": scope.session_id},
                {
                    "timezone_id": bucket.timezone_id(),
                    "local_label": bucket.local_label(),
                    "start_unix_ns": bucket.start_unix_ns(),
                    "end_unix_ns": bucket.end_unix_ns(),
                }
            ])
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&serde_json::json!({
        "source_id": source,
        "event_id": event,
        "revision": revision,
        "targets": entries,
    }))
    .unwrap()
}

fn reported_cost_observation(
    event: &str,
    revision: u32,
    at: u64,
    session: &str,
    span: (&str, &str),
    currency: &str,
    nanounits: u64,
) -> StoredObservation {
    let (trace_id, span_id) = span;
    StoredObservation {
        event_id: event.into(),
        revision,
        identity: session_identity(session),
        observed_at_unix_ns: at,
        kind: ObservationKind::ReportedCost(ReportedCost {
            currency: currency.into(),
            nanounits,
            span: Some(TraceSpanIdentity {
                trace_id: trace_id.into(),
                span_id: span_id.into(),
            }),
            native_origin: None,
        }),
    }
}

fn cost_observation_for(
    at: u64,
    session: &str,
    trace_id: &str,
    span_id: &str,
    currency: &str,
    nanounits: u64,
) -> StoredObservation {
    reported_cost_observation(
        &format!("otlp-cost:{trace_id}:{span_id}"),
        0,
        at,
        session,
        (trace_id, span_id),
        currency,
        nanounits,
    )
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
fn v2_e06_credit_only_correction_clears_partial_reason() {
    let (mut store, _scratch) = open_store("credit-correction");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![credit_observation("credit-fix", at, "session-a")],
    );
    let scope = UsageScope::new(HARNESS, Some("session-a".into())).unwrap();
    let before = store
        .query_usage_rollups(
            &usage_query(scope.clone(), vec![day.clone()]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        before.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    let before_totals = before.buckets[0].totals.as_ref().unwrap();
    assert_eq!(before_totals.combined.reports, 0);
    assert!(
        before_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::CreditUsageExcluded)
    );

    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "credit-fix",
            1,
            at,
            "session-a",
            Some(11),
        )],
    );
    let after = store
        .query_usage_rollups(&usage_query(scope, vec![day]), &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        after.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let after_totals = after.buckets[0].totals.as_ref().unwrap();
    assert_eq!(after_totals.combined.reports, 1);
    assert_eq!(after_totals.combined.sums[0], Some(11));
    assert!(
        !after_totals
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

#[test]
fn v2_e06_moved_expired_usage_correction_marks_old_bucket_unverifiable_without_new_bucket_contribution()
 {
    let (mut store, scratch) = open_store("moved-expired-usage");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10;
    let first_bucket = calendar.daily_bucket(first_at).unwrap();
    let second_at = first_at + DAY_NS;
    let second_bucket = calendar.daily_bucket(second_at).unwrap();
    assert_ne!(first_bucket, second_bucket);

    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moved-expiring-usage",
            0,
            first_at,
            "session-a",
            Some(9),
        )],
    );
    store.prune_observations_before(first_at + 10).unwrap();
    let connection = raw(&scratch);
    assert_eq!(
        scalar_i64(
            &connection,
            &format!(
                "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = '{}'",
                usage_locator_key(HARNESS, "moved-expiring-usage")
            )
        ),
        1
    );

    let query = usage_query(
        UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
        vec![first_bucket, second_bucket],
    );
    let before = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        before.buckets[0].totals.as_ref().unwrap().native.sums[0],
        Some(9)
    );
    assert_eq!(
        before.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );

    // A correction moving to the next day must not invent a second
    // contribution while the original folded contribution remains in bucket 1.
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moved-expiring-usage",
            1,
            second_at,
            "session-a",
            Some(12),
        )],
    );
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let old_totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(old_totals.native.sums[0], Some(9));
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert!(
        old_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    assert_eq!(
        page.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );
    assert!(page.buckets[1].totals.is_none());
}

#[test]
fn v2_e06_moved_expired_host_correction_marks_old_bucket_unverifiable_without_new_bucket_contribution()
 {
    let (mut store, scratch) = open_store("moved-expired-host");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10 * HOUR_NS;
    let first_bucket = calendar.hourly_bucket(first_at).unwrap();
    let second_at = first_at + HOUR_NS;
    let second_bucket = calendar.hourly_bucket(second_at).unwrap();
    assert_ne!(first_bucket, second_bucket);

    admit(
        &mut store,
        HOST,
        vec![host_observation("moved-expiring-host", 0, first_at + 1, 20)],
    );
    store.prune_observations_before(first_at + 2).unwrap();
    let connection = raw(&scratch);
    assert_eq!(
        scalar_i64(
            &connection,
            &format!(
                "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = '{}'",
                host_locator_key(HOST, "moved-expiring-host")
            )
        ),
        1
    );

    let query = host_query(vec![first_bucket, second_bucket]);
    let before = store
        .query_host_rollups(&query, &allowed(&[HOST]), None)
        .unwrap();
    assert_eq!(before.buckets[0].totals.as_ref().unwrap().sample_count, 1);
    assert_eq!(
        before.buckets[1].availability,
        HostBucketAvailability::Unavailable
    );

    admit(
        &mut store,
        HOST,
        vec![host_observation(
            "moved-expiring-host",
            1,
            second_at + 1,
            40,
        )],
    );
    let page = store
        .query_host_rollups(&query, &allowed(&[HOST]), None)
        .unwrap();
    let old_totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(old_totals.sample_count, 1);
    assert_eq!(
        old_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("20")
    );
    assert_eq!(
        page.buckets[0].availability,
        HostBucketAvailability::Partial
    );
    assert!(
        old_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    assert_eq!(
        page.buckets[1].availability,
        HostBucketAvailability::Unavailable
    );
    assert!(page.buckets[1].totals.is_none());
}

#[test]
fn v2_e06_moved_expired_usage_correction_across_multiple_prior_buckets_does_not_resurrect_tombstone()
 {
    let (mut store, _scratch) = open_store("moved-expired-usage-multi");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10;
    let first_bucket = calendar.daily_bucket(first_at).unwrap();
    let second_at = first_at + DAY_NS;
    let second_bucket = calendar.daily_bucket(second_at).unwrap();
    assert_ne!(first_bucket, second_bucket);
    let scope = UsageScope::new(HARNESS, Some("session-a".into())).unwrap();

    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moved-expiring-usage-multi",
            0,
            first_at,
            "session-a",
            Some(9),
        )],
    );
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moved-expiring-usage-multi",
            1,
            second_at,
            "session-a",
            Some(12),
        )],
    );
    store.prune_observations_before(second_at + 10).unwrap();

    let query = usage_query(scope, vec![first_bucket, second_bucket]);
    let folded = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(folded.buckets[0].totals.as_ref().unwrap().native.reports, 0);
    assert_eq!(
        folded.buckets[1].totals.as_ref().unwrap().native.sums[0],
        Some(12)
    );

    // Revision 2 moves back into the first bucket, whose removed revision was
    // kept as a tombstone while the second bucket folded revision 1.
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "moved-expiring-usage-multi",
            2,
            first_at,
            "session-a",
            Some(15),
        )],
    );
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    let first_totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(first_totals.native.reports, 0);
    assert_eq!(first_totals.native.sums[0], None);
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert!(
        first_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    let second_totals = page.buckets[1].totals.as_ref().unwrap();
    assert_eq!(second_totals.native.reports, 1);
    assert_eq!(second_totals.native.sums[0], Some(12));
    assert_eq!(
        page.buckets[1].availability,
        UsageBucketAvailability::Partial
    );
    assert!(
        second_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    assert!(
        page.buckets
            .iter()
            .all(|bucket| bucket.availability != UsageBucketAvailability::Available)
    );
}

#[test]
fn v2_e06_moved_expired_host_correction_across_multiple_prior_buckets_does_not_resurrect_tombstone()
{
    let (mut store, _scratch) = open_store("moved-expired-host-multi");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10 * HOUR_NS;
    let first_bucket = calendar.hourly_bucket(first_at + 1).unwrap();
    let second_at = first_at + HOUR_NS;
    let second_bucket = calendar.hourly_bucket(second_at + 1).unwrap();
    assert_ne!(first_bucket, second_bucket);

    admit(
        &mut store,
        HOST,
        vec![host_observation(
            "moved-expiring-host-multi",
            0,
            first_at + 1,
            20,
        )],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation(
            "moved-expiring-host-multi",
            1,
            second_at + 1,
            30,
        )],
    );
    store.prune_observations_before(second_at + 10).unwrap();

    let query = host_query(vec![first_bucket, second_bucket]);
    let folded = store
        .query_host_rollups(&query, &allowed(&[HOST]), None)
        .unwrap();
    assert_eq!(folded.buckets[0].totals.as_ref().unwrap().sample_count, 0);
    let folded_second = folded.buckets[1].totals.as_ref().unwrap();
    assert_eq!(folded_second.sample_count, 1);
    assert_eq!(
        folded_second
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );

    admit(
        &mut store,
        HOST,
        vec![host_observation(
            "moved-expiring-host-multi",
            2,
            first_at + 2,
            40,
        )],
    );
    let page = store
        .query_host_rollups(&query, &allowed(&[HOST]), None)
        .unwrap();
    let first_totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(first_totals.sample_count, 0);
    assert_eq!(
        first_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum,
        None
    );
    assert_eq!(
        page.buckets[0].availability,
        HostBucketAvailability::Partial
    );
    assert!(
        first_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    let second_totals = page.buckets[1].totals.as_ref().unwrap();
    assert_eq!(second_totals.sample_count, 1);
    assert_eq!(
        second_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );
    assert_eq!(
        page.buckets[1].availability,
        HostBucketAvailability::Partial
    );
    assert!(
        second_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
    assert!(
        page.buckets
            .iter()
            .all(|bucket| bucket.availability != HostBucketAvailability::Available)
    );
}

#[test]
fn v2_e06_unseen_older_usage_revision_outside_target_buckets_does_not_extend_rollup() {
    let (mut store, _scratch) = open_store("stale-usage");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10;
    let first_bucket = calendar.daily_bucket(first_at).unwrap();
    let second_at = first_at + DAY_NS;
    let second_bucket = calendar.daily_bucket(second_at).unwrap();
    assert_ne!(first_bucket, second_bucket);

    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "stale-usage",
            1,
            first_at,
            "session-a",
            Some(7),
        )],
    );
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "stale-usage",
            0,
            second_at,
            "session-a",
            Some(5),
        )],
    );
    let query = usage_query(
        UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
        vec![first_bucket, second_bucket],
    );
    let page = store
        .query_usage_rollups(&query, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        page.buckets[0].totals.as_ref().unwrap().native.sums[0],
        Some(7)
    );
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    assert_eq!(
        page.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );
    assert!(page.buckets[1].totals.is_none());
}

#[test]
fn v2_e06_unseen_older_host_revision_outside_target_buckets_does_not_extend_rollup() {
    let (mut store, _scratch) = open_store("stale-host");
    let calendar = RollupCalendar::utc();
    let first_at = 1_901_232_000_000_000_000u64 + 10 * HOUR_NS;
    let first_bucket = calendar.hourly_bucket(first_at).unwrap();
    let second_at = first_at + HOUR_NS;
    let second_bucket = calendar.hourly_bucket(second_at).unwrap();
    assert_ne!(first_bucket, second_bucket);

    admit(
        &mut store,
        HOST,
        vec![host_observation("stale-host", 1, first_at + 1, 30)],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("stale-host", 0, second_at + 1, 10)],
    );
    let query = host_query(vec![first_bucket, second_bucket]);
    let page = store
        .query_host_rollups(&query, &allowed(&[HOST]), None)
        .unwrap();
    let first_totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(first_totals.sample_count, 1);
    assert_eq!(
        first_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );
    assert_eq!(
        page.buckets[0].availability,
        HostBucketAvailability::Available
    );
    assert_eq!(
        page.buckets[1].availability,
        HostBucketAvailability::Unavailable
    );
    assert!(page.buckets[1].totals.is_none());
}

#[test]
fn v2_e06_unadvertised_rollup_contract_and_zero_timestamp_production_admission() {
    let scratch = Scratch::new("unadvertised");
    let mut store = CompactStore::create_fresh_v3(scratch.db()).unwrap();
    assert!(
        !store
            .available_capabilities()
            .contains(&CompactCapability::UsageRollups)
    );
    assert!(
        !store
            .available_capabilities()
            .contains(&CompactCapability::HostRollups)
    );
    assert!(
        store
            .require_capability(CompactCapability::UsageRollups)
            .is_err()
    );
    assert!(
        store
            .require_capability(CompactCapability::HostRollups)
            .is_err()
    );

    let calendar_error = store
        .configure_rollup_calendar(&RollupCalendar::utc())
        .unwrap_err();
    assert!(matches!(
        calendar_error,
        StoreError::UnsupportedCompactCapability(_)
    ));
    let query_error = store
        .query_usage_rollups(
            &usage_query(
                UsageScope::new(HARNESS, None).unwrap(),
                vec![utc_bucket("2030-04-01", 1_901_232_000)],
            ),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap_err();
    assert!(matches!(
        query_error,
        StoreError::UnsupportedCompactCapability(_)
    ));
    let host_error = store
        .query_host_rollups(
            &host_query(vec![bucket(
                "UTC",
                "2030-04-01T10",
                1_901_232_000 * 1_000_000_000,
                1_901_232_000 * 1_000_000_000 + HOUR_NS,
            )]),
            &allowed(&[HOST]),
            None,
        )
        .unwrap_err();
    assert!(matches!(
        host_error,
        StoreError::UnsupportedCompactCapability(_)
    ));
    let prune_error = store.prune_observations_before(1_901_232_000).unwrap_err();
    assert!(matches!(
        prune_error,
        StoreError::UnsupportedCompactCapability(_)
    ));

    admit(
        &mut store,
        HARNESS,
        vec![
            credit_observation("zero-credit", 0, "session-a"),
            usage_observation("zero-usage", 0, 0, "session-a", Some(4)),
        ],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("zero-host", 0, 0, 7)],
    );
    let rows = store
        .query_observations(&ObservationQuery::latest(100))
        .unwrap();
    assert!(!rows.observations.is_empty());
    let raw_connection = raw(&scratch);
    assert_eq!(
        scalar_i64(
            &raw_connection,
            "SELECT COUNT(*) FROM agenturm_observations"
        ),
        3
    );
    assert_eq!(
        scalar_i64(
            &raw_connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            &raw_connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            &raw_connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key LIKE 'e06.usage_rollup_locator:%' OR key LIKE 'e06.host_rollup_locator:%'"
        ),
        0
    );
    let opt_in_after_history = store
        .enable_unadvertised_rollup_lifecycle_for_test()
        .unwrap_err();
    assert!(
        opt_in_after_history
            .to_string()
            .contains("fresh store with no admitted history")
    );
    drop(store);
    let reopened = CompactStore::open_existing(scratch.db()).unwrap();
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::UsageRollups)
    );
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::HostRollups)
    );
    let historical_error = reopened
        .query_usage_rollups(
            &usage_query(
                UsageScope::new(HARNESS, None).unwrap(),
                vec![utc_bucket("2030-04-01", 1_901_232_000)],
            ),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap_err();
    assert!(matches!(
        historical_error,
        StoreError::UnsupportedCompactCapability(_)
    ));
    assert!(
        !reopened
            .query_observations(&ObservationQuery::latest(100))
            .unwrap()
            .observations
            .is_empty()
    );
    assert_eq!(
        scalar_i64(
            &raw_connection,
            "SELECT COUNT(*) FROM agenturm_observations"
        ),
        3
    );
}

#[test]
fn v2_e06_zero_timestamp_rollup_admission_fails_atomically() {
    let (mut store, scratch) = open_store("zero-rollup");
    let credit_error = try_admit(
        &mut store,
        HARNESS,
        vec![credit_observation("zero-credit", 0, "session-a")],
    )
    .unwrap_err();
    assert!(credit_error.to_string().contains("timestamp is zero"));
    let usage_error = try_admit(
        &mut store,
        HARNESS,
        vec![usage_observation("zero-usage", 0, 0, "session-a", Some(3))],
    )
    .unwrap_err();
    assert!(usage_error.to_string().contains("timestamp is zero"));
    let host_error = try_admit(
        &mut store,
        HOST,
        vec![host_observation("zero-host", 0, 0, 5)],
    )
    .unwrap_err();
    assert!(host_error.to_string().contains("timestamp is zero"));
    let connection = raw(&scratch);
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        0
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_history_batches"),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key LIKE 'e06.usage_rollup_locator:%' OR key LIKE 'e06.host_rollup_locator:%'"
        ),
        0
    );
    assert!(store.source_cursor(HARNESS).unwrap().is_none());
    assert!(store.source_cursor(HOST).unwrap().is_none());

    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "valid-usage",
            0,
            at,
            "session-a",
            Some(9),
        )],
    );
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day.clone()]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    assert_eq!(
        page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(9)
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups WHERE bucket_start_unix_ns = 0"
        ),
        0
    );
}

#[test]
fn v2_e06_rollup_failure_rolls_back_batch_and_retry_succeeds() {
    let (mut store, scratch) = open_store("rollback");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let event = "rollback-usage";
    let connection = raw(&scratch);
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, 'not-json')",
            [usage_locator_key(HARNESS, event)],
        )
        .unwrap();
    let batch = build_batch(
        &store,
        HARNESS,
        vec![usage_observation(event, 0, at, "session-a", Some(5))],
    );
    let error = store.admit_batch(&batch).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("usage rollup locator is invalid")
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        0
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_history_batches"),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        0
    );
    assert!(store.source_cursor(HARNESS).unwrap().is_none());
    connection
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = ?1",
            [usage_locator_key(HARNESS, event)],
        )
        .unwrap();
    store.admit_batch(&batch).unwrap();
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        1
    );
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(5)
    );

    let host_event = "rollback-host";
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, 'not-json')",
            [host_locator_key(HOST, host_event)],
        )
        .unwrap();
    let host_batch = build_batch(&store, HOST, vec![host_observation(host_event, 0, at, 11)]);
    let host_error = store.admit_batch(&host_batch).unwrap_err();
    assert!(
        host_error
            .to_string()
            .contains("host rollup locator is invalid")
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_observations WHERE event_id = 'rollback-host'"
        ),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        0
    );
    connection
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = ?1",
            [host_locator_key(HOST, host_event)],
        )
        .unwrap();
    store.admit_batch(&host_batch).unwrap();
    let hour = RollupCalendar::utc().hourly_bucket(at).unwrap();
    let host_page = store
        .query_host_rollups(
            &HostRollupQuery::new(HOST, "UTC", vec![hour]).unwrap(),
            &allowed(&[HOST]),
            None,
        )
        .unwrap();
    let host_totals = host_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(host_totals.sample_count, 1);
    assert_eq!(
        host_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("11")
    );
}

#[test]
fn v2_e06_usage_locator_limits_accept_bound_and_reject_overage_atomically() {
    let (mut store, scratch) = open_store("usage-locator");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let event = "usage-bound";
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(event, 0, at, "session-a", Some(1))],
    );
    let connection = raw(&scratch);
    let mut targets = vec![
        (UsageScope::new(HARNESS, None).unwrap(), day.clone()),
        (
            UsageScope::new(HARNESS, Some("session-a".into())).unwrap(),
            day.clone(),
        ),
    ];
    for index in 0..62 {
        targets.push((
            UsageScope::new(HARNESS, Some(format!("session-seed-{index}"))).unwrap(),
            day.clone(),
        ));
    }
    assert_eq!(targets.len(), 64);
    let seeded = usage_locator_json(HARNESS, event, 0, &targets);
    assert!(seeded.len() <= 16_384);
    connection
        .execute(
            "UPDATE agenturm_store_meta SET value = ?1 WHERE key = ?2",
            rusqlite::params![seeded, usage_locator_key(HARNESS, event)],
        )
        .unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(event, 1, at, "session-a", Some(2))],
    );
    let stored_rev1: String = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [usage_locator_key(HARNESS, event)],
            |row| row.get(0),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stored_rev1).unwrap();
    assert_eq!(parsed["revision"], 1);
    assert_eq!(parsed["targets"].as_array().unwrap().len(), 64);

    let over_error = try_admit(
        &mut store,
        HARNESS,
        vec![usage_observation(event, 2, at, "session-b", Some(4))],
    )
    .unwrap_err();
    assert!(
        over_error
            .to_string()
            .contains("usage rollup locator exceeds its target bound")
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_observations WHERE event_id = 'usage-bound' AND revision = 2"
        ),
        0
    );
    let stored_after_over: String = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [usage_locator_key(HARNESS, event)],
            |row| row.get(0),
        )
        .unwrap();
    let parsed_after_over: serde_json::Value = serde_json::from_str(&stored_after_over).unwrap();
    assert_eq!(parsed_after_over["revision"], 1);
    let page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day.clone()]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(2)
    );

    let byte_event = "usage-bytes";
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(byte_event, 0, at, "session-b", Some(1))],
    );
    let long_session = "s".repeat(240);
    let mut byte_targets = vec![(UsageScope::new(HARNESS, None).unwrap(), day.clone())];
    for index in 0..63 {
        byte_targets.push((
            UsageScope::new(HARNESS, Some(format!("{long_session}-{index:02}"))).unwrap(),
            day.clone(),
        ));
    }
    assert_eq!(byte_targets.len(), 64);
    let oversized = usage_locator_json(HARNESS, byte_event, 0, &byte_targets);
    assert!(oversized.len() > 16_384);
    connection
        .execute(
            "UPDATE agenturm_store_meta SET value = ?1 WHERE key = ?2",
            rusqlite::params![oversized, usage_locator_key(HARNESS, byte_event)],
        )
        .unwrap();
    let byte_error = try_admit(
        &mut store,
        HARNESS,
        vec![usage_observation(byte_event, 1, at, "session-b", Some(3))],
    )
    .unwrap_err();
    assert!(
        byte_error
            .to_string()
            .contains("usage rollup locator exceeds its byte limit")
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_observations WHERE event_id = 'usage-bytes' AND revision = 1"
        ),
        0
    );
}

#[test]
fn v2_e06_host_locator_union_accepts_64_buckets_and_rejects_65th_atomically() {
    let (mut store, scratch) = open_store("host-locator");
    let base = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let event = "host-moving";
    for index in 0..64u32 {
        admit(
            &mut store,
            HOST,
            vec![host_observation(
                event,
                index,
                base + u64::from(index) * HOUR_NS,
                u64::from(index) + 1,
            )],
        );
    }
    let connection = raw(&scratch);
    let stored: String = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [host_locator_key(HOST, event)],
            |row| row.get(0),
        )
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(parsed["revision"], 63);
    assert_eq!(parsed["targets"].as_array().unwrap().len(), 64);

    let over_error = try_admit(
        &mut store,
        HOST,
        vec![host_observation(event, 64, base + 64 * HOUR_NS, 99)],
    )
    .unwrap_err();
    assert!(
        over_error
            .to_string()
            .contains("host rollup locator exceeds its target bound")
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_observations WHERE event_id = 'host-moving' AND revision = 64"
        ),
        0
    );
    let stored_after: String = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [host_locator_key(HOST, event)],
            |row| row.get(0),
        )
        .unwrap();
    let parsed_after: serde_json::Value = serde_json::from_str(&stored_after).unwrap();
    assert_eq!(parsed_after["revision"], 63);
    assert_eq!(parsed_after["targets"].as_array().unwrap().len(), 64);

    let current = RollupCalendar::utc()
        .hourly_bucket(base + 63 * HOUR_NS)
        .unwrap();
    let page = store
        .query_host_rollups(
            &HostRollupQuery::new(HOST, "UTC", vec![current]).unwrap(),
            &allowed(&[HOST]),
            None,
        )
        .unwrap();
    let totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.sample_count, 1);
    assert_eq!(
        totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("64")
    );
}

#[test]
fn v2_e06_cross_batch_reported_cost_resolves_persisted_trace_spans_and_labels_unresolved() {
    let (mut store, _scratch) = open_store("cross-batch-cost");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    admit(&mut store, OTLP, vec![trace_anchor(at, "session-a")]);
    admit(
        &mut store,
        OTLP,
        vec![cost_observation_for(
            at,
            "session-a",
            "00000000000000000000000000000001",
            "0000000000000001",
            "USD",
            777,
        )],
    );
    let harness_page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day.clone()]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        harness_page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let harness_totals = harness_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(harness_totals.costs.len(), 1);
    assert_eq!(harness_totals.costs[0].currency, "USD");
    assert_eq!(harness_totals.costs[0].nanounits, "777");
    assert_eq!(harness_totals.costs[0].reports, 1);
    assert!(
        !harness_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnresolvedAttribution)
    );

    admit(
        &mut store,
        OTLP,
        vec![cost_observation_for(
            at,
            "session-a",
            "00000000000000000000000000000001",
            "00000000000000ff",
            "USD",
            111,
        )],
    );
    let otlp_page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(OTLP, None).unwrap(), vec![day.clone()]),
            &allowed(&[OTLP]),
            None,
        )
        .unwrap();
    assert_eq!(
        otlp_page.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    let otlp_totals = otlp_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(otlp_totals.costs[0].nanounits, "888");
    assert_eq!(otlp_totals.costs[0].reports, 2);
    assert!(
        otlp_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnresolvedAttribution)
    );
    let harness_after = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    let harness_totals_after = harness_after.buckets[0].totals.as_ref().unwrap();
    assert_eq!(harness_totals_after.costs[0].nanounits, "777");
    assert!(
        !harness_totals_after
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnresolvedAttribution)
    );
}

#[test]
fn v2_e06_unresolved_cost_correction_clears_partial_reason_while_details_retained() {
    let (mut store, _scratch) = open_store("unresolved-correction");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let trace_id = "00000000000000000000000000000001";
    let span_id = "00000000000000ff";
    let event = format!("otlp-cost:{trace_id}:{span_id}");
    admit(
        &mut store,
        OTLP,
        vec![reported_cost_observation(
            &event,
            0,
            at,
            "session-a",
            (trace_id, span_id),
            "USD",
            111,
        )],
    );
    let scope = UsageScope::new(OTLP, None).unwrap();
    let before = store
        .query_usage_rollups(
            &usage_query(scope.clone(), vec![day.clone()]),
            &allowed(&[OTLP]),
            None,
        )
        .unwrap();
    assert_eq!(
        before.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    let before_totals = before.buckets[0].totals.as_ref().unwrap();
    assert_eq!(before_totals.costs[0].nanounits, "111");
    assert_eq!(before_totals.costs[0].reports, 1);
    assert_eq!(before_totals.coverage.details_retained, 1);
    assert!(
        before_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnresolvedAttribution)
    );

    admit(
        &mut store,
        OTLP,
        vec![StoredObservation {
            event_id: format!("otlp:{trace_id}:{span_id}"),
            revision: 0,
            identity: session_identity("session-a"),
            observed_at_unix_ns: at,
            kind: ObservationKind::TraceSpan(TraceSpan {
                trace_id: trace_id.into(),
                span_id: span_id.into(),
                parent_span_id: None,
                target_source_id: Some(HARNESS.into()),
                target_operation_id: None,
                started_at_unix_ns: at.saturating_sub(1).max(1),
                status: TraceStatus::Ok,
            }),
        }],
    );
    admit(
        &mut store,
        OTLP,
        vec![reported_cost_observation(
            &event,
            1,
            at,
            "session-a",
            (trace_id, span_id),
            "USD",
            222,
        )],
    );
    let after = store
        .query_usage_rollups(&usage_query(scope, vec![day]), &allowed(&[OTLP]), None)
        .unwrap();
    assert_eq!(
        after.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let after_totals = after.buckets[0].totals.as_ref().unwrap();
    assert_eq!(after_totals.costs[0].nanounits, "222");
    assert_eq!(after_totals.costs[0].reports, 1);
    assert_eq!(after_totals.coverage.details_retained, 1);
    assert!(
        !after_totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnresolvedAttribution)
    );
}

#[test]
fn v2_e06_queries_enforce_authorization_and_do_not_mutate_state() {
    let (mut store, scratch) = open_store("authorization");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "auth-usage",
            0,
            at,
            "session-a",
            Some(12),
        )],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("auth-host", 0, at, 8)],
    );
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let hour = RollupCalendar::utc().hourly_bucket(at).unwrap();
    let usage_q = usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day.clone()]);
    let host_q = HostRollupQuery::new(HOST, "UTC", vec![hour.clone()]).unwrap();

    for sources in [vec![], vec![OTLP]] {
        let error = store
            .query_usage_rollups(&usage_q, &allowed(&sources), None)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("usage rollup source is outside the authorized query")
        );
        let host_error = store
            .query_host_rollups(&host_q, &allowed(&sources), None)
            .unwrap_err();
        assert!(
            host_error
                .to_string()
                .contains("host rollup source is outside the authorized query")
        );
    }
    let other_usage = UsageScope::new("other.fixture", None).unwrap();
    let other_query = usage_query(other_usage, vec![day.clone()]);
    let unknown_error = store
        .query_usage_rollups(&other_query, &allowed(&[HARNESS]), None)
        .unwrap_err();
    assert!(
        unknown_error
            .to_string()
            .contains("usage rollup source is outside the authorized query")
    );

    let connection = raw(&scratch);
    let meta_before = scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_store_meta");
    let usage_rows_before = scalar_i64(
        &connection,
        "SELECT COUNT(*) FROM agenturm_e06_usage_rollups",
    );
    let host_rows_before = scalar_i64(
        &connection,
        "SELECT COUNT(*) FROM agenturm_e06_host_rollups",
    );
    let history_before = scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_history_batches");
    let offset_before = scalar_i64(
        &connection,
        "SELECT snapshot_offset FROM agenturm_retention_state",
    );
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    let usage_page = store
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        usage_page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(12)
    );
    let pinned = usage_page.snapshot;
    let pinned_page = store
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), Some(pinned))
        .unwrap();
    assert_eq!(
        pinned_page.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .combined
            .sums[0],
        Some(12)
    );
    let host_page = store
        .query_host_rollups(&host_q, &allowed(&[HOST]), None)
        .unwrap();
    let host_totals = host_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(
        host_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("8")
    );
    connection.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_store_meta"),
        meta_before
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        usage_rows_before
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        host_rows_before
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_history_batches"),
        history_before
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT snapshot_offset FROM agenturm_retention_state"
        ),
        offset_before
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = 'e06.compact_retention_job'"
        ),
        0
    );
}

#[test]
fn v2_e06_calendar_is_required_and_reconfiguration_only_affects_future_admissions() {
    let scratch = Scratch::new("calendar");
    let mut store = CompactStore::create_fresh_v3(scratch.db()).unwrap();
    store
        .enable_unadvertised_rollup_lifecycle_for_test()
        .unwrap();
    let at = 1_901_232_000_000_000_000u64 + 23 * HOUR_NS + 30 * 60 * 1_000_000_000;
    let missing_calendar = try_admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-a", 0, at, "session-a", Some(5))],
    )
    .unwrap_err();
    assert!(
        missing_calendar
            .to_string()
            .contains("rollup calendar is not configured")
    );
    let connection = raw(&scratch);
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        0
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_history_batches"),
        0
    );

    let utc = RollupCalendar::utc();
    store.configure_rollup_calendar(&utc).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-a", 0, at, "session-a", Some(5))],
    );
    let utc_day = utc.daily_bucket(at).unwrap();
    let plus = RollupCalendar::new("Test/PlusOne", 3_600, vec![]).unwrap();
    store.configure_rollup_calendar(&plus).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-b", 0, at, "session-b", Some(7))],
    );
    let plus_day = plus.daily_bucket(at).unwrap();
    assert_ne!(utc_day.local_label(), plus_day.local_label());
    assert_ne!(utc_day.start_unix_ns(), plus_day.start_unix_ns());
    assert_ne!(utc_day.timezone_id(), plus_day.timezone_id());

    let utc_page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![utc_day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        utc_page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(5)
    );
    let plus_page = store
        .query_usage_rollups(
            &usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![plus_day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        plus_page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(7)
    );
}

#[test]
fn v2_e06_calendar_reconfiguration_correction_updates_original_usage_bucket_once() {
    let (mut store, _scratch) = open_store("calendar-correction-usage");
    let utc = RollupCalendar::utc();
    let at = 1_901_232_000_000_000_000u64 + 23 * HOUR_NS + 30 * 60 * 1_000_000_000;
    let utc_day = utc.daily_bucket(at).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-a", 0, at, "session-a", Some(5))],
    );
    let plus = RollupCalendar::new("Test/PlusOne", 3_600, vec![]).unwrap();
    store.configure_rollup_calendar(&plus).unwrap();
    let plus_day = plus.daily_bucket(at).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-b", 0, at, "session-b", Some(7))],
    );
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("cal-a", 1, at, "session-a", Some(9))],
    );

    let scope = UsageScope::new(HARNESS, None).unwrap();
    let utc_page = store
        .query_usage_rollups(
            &usage_query(scope.clone(), vec![utc_day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        utc_page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let utc_totals = utc_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(utc_totals.combined.reports, 1);
    assert_eq!(utc_totals.combined.sums[0], Some(9));
    assert!(utc_totals.coverage.partial_reasons.is_empty());

    let plus_page = store
        .query_usage_rollups(
            &usage_query(scope, vec![plus_day]),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap();
    assert_eq!(
        plus_page.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let plus_totals = plus_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(plus_totals.combined.reports, 1);
    assert_eq!(plus_totals.combined.sums[0], Some(7));
    assert!(plus_totals.coverage.partial_reasons.is_empty());
}

#[test]
fn v2_e06_calendar_reconfiguration_correction_updates_original_host_bucket_once() {
    let (mut store, _scratch) = open_store("calendar-correction-host");
    let utc = RollupCalendar::utc();
    let at = 1_901_232_000_000_000_000u64 + 23 * HOUR_NS + 30 * 60 * 1_000_000_000;
    let utc_hour = utc.hourly_bucket(at).unwrap();
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-a", 0, at, 20)],
    );
    let plus = RollupCalendar::new("Test/PlusOne", 3_600, vec![]).unwrap();
    store.configure_rollup_calendar(&plus).unwrap();
    let plus_hour = plus.hourly_bucket(at).unwrap();
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-b", 0, at, 30)],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("host-a", 1, at, 50)],
    );

    let utc_page = store
        .query_host_rollups(&host_query(vec![utc_hour]), &allowed(&[HOST]), None)
        .unwrap();
    assert_eq!(
        utc_page.buckets[0].availability,
        HostBucketAvailability::Available
    );
    let utc_totals = utc_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(utc_totals.sample_count, 1);
    assert_eq!(
        utc_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("50")
    );
    assert!(utc_totals.coverage.partial_reasons.is_empty());

    let plus_page = store
        .query_host_rollups(&host_query(vec![plus_hour]), &allowed(&[HOST]), None)
        .unwrap();
    assert_eq!(
        plus_page.buckets[0].availability,
        HostBucketAvailability::Available
    );
    let plus_totals = plus_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(plus_totals.sample_count, 1);
    assert_eq!(
        plus_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );
    assert!(plus_totals.coverage.partial_reasons.is_empty());
}

#[test]
fn v2_e06_bounded_resumable_retention_folds_cleans_versions_and_retains_locators() {
    let (mut store, scratch) = open_store("bounded-retention");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let hour = RollupCalendar::utc().hourly_bucket(at).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![
            usage_observation("ret-a", 0, at + 1, "session-a", Some(10)),
            usage_observation("ret-b", 0, at + 2, "session-a", Some(20)),
            usage_observation("ret-c", 0, at + 3, "session-a", Some(30)),
        ],
    );
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation("ret-a", 1, at + 4, "session-a", Some(15))],
    );
    admit(
        &mut store,
        HOST,
        vec![
            host_observation("host-ret-a", 0, at + 1, 20),
            host_observation("host-ret-b", 0, at + 2, 30),
        ],
    );
    let usage_q = usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day.clone()]);
    let host_q = HostRollupQuery::new(HOST, "UTC", vec![hour.clone()]).unwrap();
    let before = store
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    let before_totals = before.buckets[0].totals.as_ref().unwrap();
    assert_eq!(before_totals.combined.sums[0], Some(65));
    assert_eq!(before_totals.coverage.details_retained, 3);
    let pinned = before.snapshot;
    let host_before = store
        .query_host_rollups(&host_q, &allowed(&[HOST]), None)
        .unwrap();
    let host_before_totals = host_before.buckets[0].totals.as_ref().unwrap();
    assert_eq!(host_before_totals.sample_count, 2);
    assert_eq!(
        host_before_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("50")
    );

    let cutoff = at + 100;
    let connection = raw(&scratch);
    let mut removed = 0usize;
    let mut batches = 0usize;
    loop {
        let (outcome, completed) = store
            .prune_observations_before_batch_for_test(cutoff, 1)
            .unwrap();
        assert_eq!(outcome.cutoff_unix_ns, cutoff);
        assert!(outcome.removed_observations <= 1);
        removed += outcome.removed_observations;
        batches += 1;
        if batches == 1 {
            assert!(!completed);
            assert_eq!(
                scalar_i64(
                    &connection,
                    "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = 'e06.compact_retention_job'"
                ),
                1
            );
            let expired = store
                .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), Some(pinned))
                .unwrap_err();
            assert!(matches!(expired, StoreError::ExpiredHistorySnapshot { .. }));
        }
        let current_usage = store
            .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
            .unwrap();
        assert_eq!(
            current_usage.buckets[0]
                .totals
                .as_ref()
                .unwrap()
                .combined
                .sums[0],
            Some(65)
        );
        let current_host = store
            .query_host_rollups(&host_q, &allowed(&[HOST]), None)
            .unwrap();
        assert_eq!(
            current_host.buckets[0]
                .totals
                .as_ref()
                .unwrap()
                .sample_count,
            2
        );
        if completed {
            break;
        }
        assert!(batches < 200, "bounded batches should make progress");
    }
    assert!(batches > 2);
    assert_eq!(removed, 6);
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = 'e06.compact_retention_job'"
        ),
        0
    );
    for key in [
        usage_locator_key(HARNESS, "ret-a"),
        usage_locator_key(HARNESS, "ret-b"),
        usage_locator_key(HARNESS, "ret-c"),
        host_locator_key(HOST, "host-ret-a"),
        host_locator_key(HOST, "host-ret-b"),
    ] {
        let present: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = ?1",
                [&key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(present, 1, "retained locator {key}");
    }
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM (SELECT DISTINCT source_id, session_id, timezone_id, local_label, bucket_start_unix_ns, bucket_end_unix_ns FROM agenturm_e06_usage_rollups)"
        )
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
        ),
        2
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM (SELECT DISTINCT source_id, timezone_id, local_label, bucket_start_unix_ns, bucket_end_unix_ns FROM agenturm_e06_host_rollups)"
        )
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
        ),
        1
    );
    let after = store
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    let after_totals = after.buckets[0].totals.as_ref().unwrap();
    assert_eq!(after_totals.combined.sums[0], Some(65));
    assert_eq!(after_totals.coverage.details_expired, 3);
    assert_eq!(after_totals.coverage.details_retained, 0);
    let after_host = store
        .query_host_rollups(&host_q, &allowed(&[HOST]), None)
        .unwrap();
    let after_host_totals = after_host.buckets[0].totals.as_ref().unwrap();
    assert_eq!(after_host_totals.sample_count, 2);
    assert_eq!(after_host_totals.coverage.details_expired, 2);
    assert_eq!(after_host_totals.coverage.details_retained, 0);
    assert_eq!(
        after_host_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("50")
    );

    let no_op = store.prune_observations_before(cutoff).unwrap();
    assert_eq!(no_op.removed_observations, 0);
    assert_eq!(no_op.cutoff_unix_ns, cutoff);
    let decrease = store.prune_observations_before(cutoff - 1).unwrap_err();
    assert!(
        decrease
            .to_string()
            .contains("retention cutoff cannot decrease")
    );
}

#[test]
fn v2_e06_interrupted_retention_job_resumes_after_reopen() {
    let (mut store, scratch) = open_store("recovery");
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    let day = RollupCalendar::utc().daily_bucket(at).unwrap();
    let hour = RollupCalendar::utc().hourly_bucket(at).unwrap();
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            "recover-usage",
            0,
            at + 1,
            "session-a",
            Some(10),
        )],
    );
    admit(
        &mut store,
        HOST,
        vec![host_observation("recover-host", 0, at + 1, 20)],
    );
    let usage_q = usage_query(UsageScope::new(HARNESS, None).unwrap(), vec![day]);
    let host_q = HostRollupQuery::new(HOST, "UTC", vec![hour]).unwrap();
    let cutoff = at + 100;
    let (first, completed) = store
        .prune_observations_before_batch_for_test(cutoff, 1)
        .unwrap();
    assert!(!completed);
    assert_eq!(first.removed_observations, 0);
    let connection = raw(&scratch);
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = 'e06.compact_retention_job'"
        ),
        1
    );
    drop(store);

    let mut reopened = CompactStore::open_existing(scratch.db()).unwrap();
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::UsageRollups)
    );
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::HostRollups)
    );
    let not_fresh = reopened
        .enable_unadvertised_rollup_lifecycle_for_test()
        .unwrap_err();
    assert!(not_fresh.to_string().contains("fresh v3 or newer store"));
    let usage_page = reopened
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        usage_page.buckets[0].totals.as_ref().unwrap().combined.sums[0],
        Some(10)
    );
    let host_page = reopened
        .query_host_rollups(&host_q, &allowed(&[HOST]), None)
        .unwrap();
    let host_totals = host_page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(host_totals.sample_count, 1);
    assert_eq!(
        host_totals
            .metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("20")
    );
    let mismatch = reopened
        .prune_observations_before_batch_for_test(cutoff + DAY_NS, 1)
        .unwrap_err();
    assert!(
        mismatch
            .to_string()
            .contains("different compact retention cutoff")
    );
    reopened.prune_observations_before(cutoff).unwrap();
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        0
    );
    assert_eq!(
        scalar_i64(
            &connection,
            "SELECT COUNT(*) FROM agenturm_store_meta WHERE key = 'e06.compact_retention_job'"
        ),
        0
    );
    let resumed_usage = reopened
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        resumed_usage.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .combined
            .sums[0],
        Some(10)
    );
    let resumed_host = reopened
        .query_host_rollups(&host_q, &allowed(&[HOST]), None)
        .unwrap();
    assert_eq!(
        resumed_host.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .sample_count,
        1
    );
    drop(reopened);
    let final_open = CompactStore::open_existing(scratch.db()).unwrap();
    let final_usage = final_open
        .query_usage_rollups(&usage_q, &allowed(&[HARNESS]), None)
        .unwrap();
    assert_eq!(
        final_usage.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .combined
            .sums[0],
        Some(10)
    );
}

fn assert_gated_compact_format(mut store: CompactStore, scratch: &Scratch, label: &str) {
    let at = 1_901_232_000_000_000_000u64 + 5 * HOUR_NS;
    assert!(
        !store
            .available_capabilities()
            .contains(&CompactCapability::UsageRollups)
    );
    assert!(
        !store
            .available_capabilities()
            .contains(&CompactCapability::HostRollups)
    );
    let calendar_error = store
        .configure_rollup_calendar(&RollupCalendar::utc())
        .unwrap_err();
    assert!(
        matches!(calendar_error, StoreError::UnsupportedCompactCapability(_)),
        "{label}"
    );
    let usage_error = store
        .query_usage_rollups(
            &usage_query(
                UsageScope::new(HARNESS, None).unwrap(),
                vec![RollupCalendar::utc().daily_bucket(at).unwrap()],
            ),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(usage_error, StoreError::UnsupportedCompactCapability(_)),
        "{label}"
    );
    let host_error = store
        .query_host_rollups(
            &host_query(vec![RollupCalendar::utc().hourly_bucket(at).unwrap()]),
            &allowed(&[HOST]),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(host_error, StoreError::UnsupportedCompactCapability(_)),
        "{label}"
    );
    let prune_error = store.prune_observations_before(at).unwrap_err();
    assert!(
        matches!(prune_error, StoreError::UnsupportedCompactCapability(_)),
        "{label}"
    );
    admit(
        &mut store,
        HARNESS,
        vec![usage_observation(
            &format!("compat-{label}"),
            0,
            at,
            "session-a",
            Some(21),
        )],
    );
    let connection = raw(scratch);
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        1,
        "{label}"
    );
    let has_usage_table = table_exists(&connection, "agenturm_e06_usage_rollups");
    let has_host_table = table_exists(&connection, "agenturm_e06_host_rollups");
    if label == "v2" {
        assert!(!has_usage_table, "v2 has no rollup tables");
        assert!(!has_host_table, "v2 has no rollup tables");
    } else {
        assert!(has_usage_table, "{label} has no usage rollup rows");
        assert!(has_host_table, "{label} has no host rollup rows");
        assert_eq!(
            scalar_i64(
                &connection,
                "SELECT COUNT(*) FROM agenturm_e06_usage_rollups"
            ),
            0,
            "{label}"
        );
        assert_eq!(
            scalar_i64(
                &connection,
                "SELECT COUNT(*) FROM agenturm_e06_host_rollups"
            ),
            0,
            "{label}"
        );
    }
    drop(store);
    let mut reopened = CompactStore::open_existing(scratch.db()).unwrap();
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::UsageRollups),
        "{label}"
    );
    assert!(
        !reopened
            .available_capabilities()
            .contains(&CompactCapability::HostRollups),
        "{label}"
    );
    let historical_error = reopened
        .query_usage_rollups(
            &usage_query(
                UsageScope::new(HARNESS, None).unwrap(),
                vec![RollupCalendar::utc().daily_bucket(at).unwrap()],
            ),
            &allowed(&[HARNESS]),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(
            historical_error,
            StoreError::UnsupportedCompactCapability(_)
        ),
        "{label}"
    );
    assert!(
        matches!(
            reopened.prune_observations_before(at).unwrap_err(),
            StoreError::UnsupportedCompactCapability(_)
        ),
        "{label}"
    );
    assert!(
        !reopened
            .query_observations(&ObservationQuery::latest(100))
            .unwrap()
            .observations
            .is_empty()
    );
    assert_eq!(
        scalar_i64(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        1,
        "{label}"
    );
}

#[test]
fn v2_e06_v2_v3_v4_v5_formats_never_advertise_or_activate_rollups() {
    let scratch_v2 = Scratch::new("compat-v2");
    assert_gated_compact_format(
        CompactStore::create_fresh(scratch_v2.db()).unwrap(),
        &scratch_v2,
        "v2",
    );
    let scratch_v3 = Scratch::new("compat-v3");
    assert_gated_compact_format(
        CompactStore::create_fresh_v3(scratch_v3.db()).unwrap(),
        &scratch_v3,
        "v3",
    );
    let scratch_v4 = Scratch::new("compat-v4");
    assert_gated_compact_format(
        CompactStore::create_fresh_v4(scratch_v4.db()).unwrap(),
        &scratch_v4,
        "v4",
    );
    let scratch_v5 = Scratch::new("compat-v5");
    assert_gated_compact_format(
        CompactStore::create_fresh_v5(scratch_v5.db()).unwrap(),
        &scratch_v5,
        "v5",
    );
}
