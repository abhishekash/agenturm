//! Synthetic transaction-level E06 contract tests.
//!
//! The E06 module fragments are exercised without compact-store registration;
//! the orchestrator composes and validates the final v3 inventory.

#[path = "../src/host_rollup.rs"]
mod host_rollup;
#[path = "../src/rollup_bucket.rs"]
mod rollup_bucket;
#[path = "../src/usage_rollup.rs"]
mod usage_rollup;

use agenturm_kernel::{HostPlatform, HostSample, ReadSnapshot};
use host_rollup::{
    HostBucketAvailability, HostMetric, HostRollup, HostRollupQuery, HostRollupUpdate,
    HostSampleRecord, apply_host_rollup_in, expire_host_rollup_details_in,
    install_host_rollup_schema, query_host_rollups_in,
};
use rollup_bucket::{BucketZoneIdentity, CoverageReason, TimeBucket, TimeBucketSeries};
use rusqlite::Connection;
use usage_rollup::{
    UsageAttribution, UsageBucketAvailability, UsageEvidence, UsageRecord, UsageRollup,
    UsageRollupQuery, UsageRollupUpdate, UsageScope, UsageValues, apply_usage_rollup_in,
    expire_usage_rollup_details_in, install_usage_rollup_schema, mark_usage_rollup_partial_in,
    query_usage_rollups_in,
};

const HOUR_NS: u64 = 3_600_000_000_000;
const DAY_NS: u64 = 86_400_000_000_000;
const TOMBSTONE_CAPACITY: usize = 16_384;

fn bucket(zone: &str, label: &str, start: u64, end: u64) -> TimeBucket {
    TimeBucket::new(zone, label, start, end).unwrap()
}

fn setup() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    install_usage_rollup_schema(&connection).unwrap();
    install_host_rollup_schema(&connection).unwrap();
    connection
}

fn usage_record(
    source: &str,
    event: &str,
    revision: u32,
    at: u64,
    session: Option<&str>,
    evidence: UsageEvidence,
) -> UsageRecord {
    UsageRecord {
        source_id: source.into(),
        event_id: event.into(),
        revision,
        observed_at_unix_ns: at,
        session_id: session.map(str::to_owned),
        unresolved_attribution: false,
        evidence,
    }
}

fn native(source: &str, event: &str, at: u64, session: &str, input: Option<u64>) -> UsageRecord {
    usage_record(
        source,
        event,
        0,
        at,
        Some(session),
        UsageEvidence::Native(UsageValues::new([input, None, None, None, None, None])),
    )
}

fn host_record(event: &str, revision: u32, at: u64, load: Option<u64>) -> HostSampleRecord {
    HostSampleRecord {
        source_id: "host.fixture".into(),
        event_id: event.into(),
        revision,
        observed_at_unix_ns: at,
        sample: HostSample {
            boot_id: "12345678-1234-1234-1234-123456789abc".into(),
            hostname: Some("fixture-host".into()),
            platform: Some(HostPlatform::Linux),
            clock_ticks_per_second: Some(100),
            cpu: None,
            load_1m_milli: load,
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: Some(1024),
            memory_available_bytes: Some(512),
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: Vec::new(),
            processes_partial: false,
        },
    }
}

fn usage_query(scope: UsageScope, buckets: Vec<TimeBucket>) -> UsageRollupQuery {
    UsageRollupQuery::new(scope, buckets[0].timezone_id().to_owned(), buckets).unwrap()
}

fn host_query(buckets: Vec<TimeBucket>) -> HostRollupQuery {
    HostRollupQuery::new("host.fixture", buckets[0].timezone_id().to_owned(), buckets).unwrap()
}

#[test]
fn v2_e06_bucket_identity_requires_explicit_zone_and_validated_utc_bounds() {
    assert!(BucketZoneIdentity::new("").is_err());
    assert!(BucketZoneIdentity::new("America//New_York").is_err());
    assert!(BucketZoneIdentity::new("/America/New_York").is_err());
    assert!(TimeBucket::new("UTC", "2030-01-01", 10, 10).is_err());
    assert!(TimeBucket::new("UTC", "2030-01-01", 11, 10).is_err());
    assert!(TimeBucket::new("UTC", "2030-01-01", 0, i64::MAX as u64 + 1).is_err());

    let original = bucket("America/New_York", "2030-01-01", 10, 20);
    let encoded = serde_json::to_value(&original).unwrap();
    assert_eq!(encoded["timezone_id"], "America/New_York");
    // Keep the existing flat serialized format so stored rollup states remain
    // readable while the in-memory bucket uses validated bounds.
    assert_eq!(encoded["start_unix_ns"], 10);
    assert_eq!(encoded["end_unix_ns"], 20);
    let decoded: TimeBucket = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, original);
    let invalid_bounds: TimeBucket = serde_json::from_value(serde_json::json!({
        "timezone_id": "UTC",
        "local_label": "2030-01-01",
        "start_unix_ns": 20,
        "end_unix_ns": 10,
    }))
    .unwrap();
    assert!(invalid_bounds.validate().is_err());

    assert!(
        TimeBucketSeries::new(
            "America/New_York",
            vec![
                bucket("America/New_York", "first", 10, 20),
                bucket("UTC", "second", 20, 30),
            ],
        )
        .is_err()
    );
}

#[test]
fn v2_e06_boundary_midnight_and_dst_assign_each_record_once() {
    let zone = "America/New_York";
    let spring = vec![
        bucket(zone, "2024-03-09", 0, DAY_NS),
        // The local spring-forward day is 23 hours, not a fixed 24-hour slot.
        bucket(zone, "2024-03-10", DAY_NS, DAY_NS + 23 * HOUR_NS),
        bucket(
            zone,
            "2024-03-11",
            DAY_NS + 23 * HOUR_NS,
            2 * DAY_NS + 23 * HOUR_NS,
        ),
    ];
    let calendar = TimeBucketSeries::new(zone, spring.clone()).unwrap();
    for (timestamp, expected) in [
        (DAY_NS - 1, "2024-03-09"),
        (DAY_NS, "2024-03-10"),
        (DAY_NS + 23 * HOUR_NS - 1, "2024-03-10"),
        (DAY_NS + 23 * HOUR_NS, "2024-03-11"),
    ] {
        assert_eq!(
            calendar.bucket_for(timestamp).unwrap().local_label(),
            expected,
            "half-open boundary at {timestamp}"
        );
    }
    assert!(calendar.bucket_for(2 * DAY_NS + 23 * HOUR_NS).is_none());
    assert!(
        TimeBucketSeries::new(
            zone,
            vec![bucket(zone, "first", 1, 3), bucket(zone, "overlap", 2, 4)]
        )
        .is_err()
    );

    // DST fall-back repeats 01:00. Equal local labels stay distinct by their
    // explicit half-open UTC bounds and each sample lands in one occurrence.
    let repeated_start = 3 * DAY_NS;
    let repeated_hour = vec![
        bucket(
            zone,
            "2024-11-03T01",
            repeated_start,
            repeated_start + HOUR_NS,
        ),
        bucket(
            zone,
            "2024-11-03T01",
            repeated_start + HOUR_NS,
            repeated_start + 2 * HOUR_NS,
        ),
        bucket(
            zone,
            "2024-11-03T02",
            repeated_start + 2 * HOUR_NS,
            repeated_start + 3 * HOUR_NS,
        ),
    ];
    let fall = TimeBucketSeries::new(zone, repeated_hour.clone()).unwrap();
    assert_eq!(
        fall.bucket_for(repeated_start + HOUR_NS - 1)
            .unwrap()
            .start_unix_ns(),
        repeated_start
    );
    assert_eq!(
        fall.bucket_for(repeated_start + HOUR_NS)
            .unwrap()
            .start_unix_ns(),
        repeated_start + HOUR_NS
    );
    assert_eq!(
        fall.bucket_for(repeated_start + 2 * HOUR_NS)
            .unwrap()
            .local_label(),
        "2024-11-03T02"
    );

    let connection = setup();
    let host = host_query(repeated_hour.clone());
    let tx = connection.unchecked_transaction().unwrap();
    for (index, window) in repeated_hour.iter().enumerate() {
        apply_host_rollup_in(
            &tx,
            &HostRollupUpdate {
                source_id: "host.fixture".into(),
                bucket: window.clone(),
                history_sequence: 1,
                record: host_record(
                    &format!("fold-{index}"),
                    0,
                    window.start_unix_ns(),
                    Some(index as u64),
                ),
            },
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    let page = query_host_rollups_in(&tx, &host, ReadSnapshot::new(1, None)).unwrap();
    assert_eq!(page.buckets.len(), 3);
    assert!(
        page.buckets
            .iter()
            .all(|row| row.availability == HostBucketAvailability::Available)
    );
    assert_eq!(
        page.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .bucket
            .start_unix_ns(),
        repeated_start
    );
    assert_eq!(
        page.buckets[1]
            .totals
            .as_ref()
            .unwrap()
            .bucket
            .start_unix_ns(),
        repeated_start + HOUR_NS
    );
    tx.commit().unwrap();

    // DDL duplicates the contract identity and coverage fields; it does not
    // force a fixed UTC day length or collapse the two repeated hours.
    let usage_columns = table_columns(&connection, "agenturm_e06_usage_rollups");
    for expected in [
        "session_id",
        "timezone_id",
        "local_label",
        "bucket_start_unix_ns",
        "bucket_end_unix_ns",
        "history_sequence",
        "schema_version",
        "coverage_complete",
        "details_expired",
        "state_json",
    ] {
        assert!(usage_columns.contains(&expected.to_owned()), "{expected}");
    }
}

#[test]
fn v2_e06_ambiguous_linked_usage_keeps_contributions_and_preserves_costs() {
    let connection = setup();
    let window = bucket("UTC", "2030-01-02", DAY_NS, 2 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", None).unwrap();
    let first_native = native(
        "harness.fixture",
        "native-a",
        DAY_NS + 1,
        "session-a",
        Some(10),
    );
    let attribution = Some(UsageAttribution {
        target_source_id: "harness.fixture".into(),
        target_session_id: Some("session-a".into()),
    });
    let tx = connection.unchecked_transaction().unwrap();
    for record in [
        first_native.clone(),
        native(
            "harness.fixture",
            "native-b",
            DAY_NS + 2,
            "session-a",
            Some(20),
        ),
        native(
            "harness.fixture",
            "native-unrelated-session",
            DAY_NS + 3,
            "session-b",
            Some(7),
        ),
        usage_record(
            "otlp.fixture",
            "span-a",
            0,
            DAY_NS + 4,
            Some("collector-session"),
            UsageEvidence::Span {
                values: UsageValues::new([Some(50), Some(5), None, None, None, None]),
                attribution: attribution.clone(),
            },
        ),
        usage_record(
            "otlp.fixture",
            "reported-cost-a",
            0,
            DAY_NS + 5,
            Some("collector-session"),
            UsageEvidence::ReportedCost {
                currency: "USD".into(),
                nanounits: 0,
                attribution: attribution.clone(),
            },
        ),
        usage_record(
            "otlp.fixture",
            "reported-cost-b",
            0,
            DAY_NS + 6,
            Some("collector-session"),
            UsageEvidence::ReportedCost {
                currency: "USD".into(),
                nanounits: 123,
                attribution,
            },
        ),
    ] {
        apply_usage_rollup_in(
            &tx,
            &UsageRollupUpdate {
                scope: scope.clone(),
                bucket: window.clone(),
                history_sequence: 1,
                record,
            },
        )
        .unwrap();
    }
    // Exact replay is a no-op; an active same-revision conflict fails closed.
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: window.clone(),
            history_sequence: 1,
            record: first_native.clone(),
        },
    )
    .unwrap();
    let mut conflicting = first_native;
    conflicting.evidence =
        UsageEvidence::Native(UsageValues::new([Some(11), None, None, None, None, None]));
    assert!(
        apply_usage_rollup_in(
            &tx,
            &UsageRollupUpdate {
                scope: scope.clone(),
                bucket: window.clone(),
                history_sequence: 1,
                record: conflicting,
            },
        )
        .is_err()
    );
    tx.commit().unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    let page = query_usage_rollups_in(
        &tx,
        &usage_query(scope, vec![window]),
        ReadSnapshot::new(1, None),
    )
    .unwrap();
    let totals = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(
        page.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert_eq!(totals.native.reports, 3);
    assert_eq!(totals.native.sums[0], Some(37));
    assert_eq!(totals.span.reports, 1);
    assert_eq!(totals.span.sums[0], Some(50));
    assert_eq!(totals.combined.reports, 4);
    assert_eq!(totals.combined.sums[0], Some(87));
    assert_eq!(totals.combined.sums[1], Some(5));
    assert_eq!(totals.possibly_overlapping_native_reports, 2);
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::AmbiguousUsageOverlap)
    );
    assert!(!totals.coverage.complete);
    assert_eq!(totals.costs.len(), 1);
    assert_eq!(totals.costs[0].currency, "USD");
    assert_eq!(totals.costs[0].nanounits, "123");
    assert_eq!(totals.costs[0].reports, 2);
    tx.commit().unwrap();
}

#[test]
fn v2_e06_ambiguous_usage_coverage_clears_after_attribution_correction() {
    let connection = setup();
    let window = bucket("UTC", "2030-01-03", 2 * DAY_NS, 3 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", None).unwrap();
    let span = |revision, target_session: &str| {
        usage_record(
            "otlp.fixture",
            "corrected-span",
            revision,
            2 * DAY_NS + 2,
            Some("collector-session"),
            UsageEvidence::Span {
                values: UsageValues::new([Some(5), None, None, None, None, None]),
                attribution: Some(UsageAttribution {
                    target_source_id: "harness.fixture".into(),
                    target_session_id: Some(target_session.into()),
                }),
            },
        )
    };
    let tx = connection.unchecked_transaction().unwrap();
    for record in [
        native(
            "harness.fixture",
            "native-session-a",
            2 * DAY_NS + 1,
            "session-a",
            Some(7),
        ),
        span(0, "session-a"),
    ] {
        apply_usage_rollup_in(
            &tx,
            &UsageRollupUpdate {
                scope: scope.clone(),
                bucket: window.clone(),
                history_sequence: 1,
                record,
            },
        )
        .unwrap();
    }
    tx.commit().unwrap();

    let query = usage_query(scope.clone(), vec![window.clone()]);
    let tx = connection.unchecked_transaction().unwrap();
    let overlapping = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(1, None)).unwrap();
    assert_eq!(
        overlapping.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    assert_eq!(
        overlapping.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .possibly_overlapping_native_reports,
        1
    );
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: window,
            history_sequence: 2,
            record: span(1, "session-b"),
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let corrected = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(2, None)).unwrap();
    let totals = corrected.buckets[0].totals.as_ref().unwrap();
    assert_eq!(
        corrected.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    assert_eq!(totals.possibly_overlapping_native_reports, 0);
    assert_eq!(totals.native.sums[0], Some(7));
    assert_eq!(totals.span.sums[0], Some(5));
    assert!(
        !totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::AmbiguousUsageOverlap)
    );
    tx.commit().unwrap();
}

#[test]
fn v2_e06_missing_counters_and_partial_coverage_remain_labelled() {
    let connection = setup();
    let window = bucket("UTC", "2030-02-01", 2 * DAY_NS, 3 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", Some("session-a".into())).unwrap();
    let update = UsageRollupUpdate {
        scope: scope.clone(),
        bucket: window.clone(),
        history_sequence: 1,
        record: native(
            "harness.fixture",
            "unknown-zero",
            2 * DAY_NS + 1,
            "session-a",
            None,
        ),
    };
    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(&tx, &update).unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let query = usage_query(scope.clone(), vec![window.clone()]);
    let initial = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(1, None)).unwrap();
    let totals = initial.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.sums[0], None);
    assert_eq!(totals.native.known_reports[0], 0);
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    // A neighbouring session is outside the exact query scope.
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: window.clone(),
            history_sequence: 2,
            record: native(
                "harness.fixture",
                "other-session",
                2 * DAY_NS + 2,
                "session-b",
                Some(99),
            ),
        },
    )
    .unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: window.clone(),
            history_sequence: 2,
            record: usage_record(
                "harness.fixture",
                "explicit-zero",
                0,
                2 * DAY_NS + 2,
                Some("session-a"),
                UsageEvidence::Native(UsageValues::new([Some(0), None, None, None, None, None])),
            ),
        },
    )
    .unwrap();
    mark_usage_rollup_partial_in(&tx, &scope, &window, 2, CoverageReason::ScanLimit).unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let historical = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(1, None)).unwrap();
    assert_eq!(
        historical.buckets[0].availability,
        UsageBucketAvailability::Available
    );
    let latest = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(2, None)).unwrap();
    assert_eq!(
        latest.buckets[0].availability,
        UsageBucketAvailability::Partial
    );
    let totals = latest.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.sums[0], Some(0));
    assert_eq!(totals.native.known_reports[0], 1);
    assert_eq!(totals.native.reports, 2);
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::ScanLimit)
    );
    tx.commit().unwrap();
}

#[test]
fn v2_e06_late_correction_recomputes_affected_buckets_at_watermark() {
    let connection = setup();
    let first = bucket("UTC", "2030-03-01", 3 * DAY_NS, 4 * DAY_NS);
    let second = bucket("UTC", "2030-03-02", 4 * DAY_NS, 5 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", Some("session-a".into())).unwrap();
    let query = usage_query(scope.clone(), vec![first.clone(), second.clone()]);
    let original = native(
        "harness.fixture",
        "late-event",
        3 * DAY_NS + 1,
        "session-a",
        Some(5),
    );
    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: first.clone(),
            history_sequence: 1,
            record: original.clone(),
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let correction = usage_record(
        "harness.fixture",
        "late-event",
        1,
        4 * DAY_NS + 1,
        Some("session-a"),
        UsageEvidence::Native(UsageValues::new([Some(8), None, None, None, None, None])),
    );
    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: first.clone(),
            history_sequence: 2,
            record: correction.clone(),
        },
    )
    .unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: second.clone(),
            history_sequence: 2,
            record: correction,
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let pinned = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(1, None)).unwrap();
    assert_eq!(
        pinned.buckets[0].totals.as_ref().unwrap().native.sums[0],
        Some(5)
    );
    assert_eq!(
        pinned.buckets[1].availability,
        UsageBucketAvailability::Unavailable
    );
    let current = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(2, None)).unwrap();
    assert_eq!(
        current.buckets[0].totals.as_ref().unwrap().native.sums[0],
        None
    );
    assert_eq!(
        current.buckets[1].totals.as_ref().unwrap().native.sums[0],
        Some(8)
    );
    tx.commit().unwrap();

    let host_window = bucket("UTC", "2030-03-01T10", 12 * HOUR_NS, 13 * HOUR_NS);
    let tx = connection.unchecked_transaction().unwrap();
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: host_window.clone(),
            history_sequence: 10,
            record: host_record("host-late", 0, 12 * HOUR_NS + 1, Some(20)),
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let correction = host_record("host-late", 1, 12 * HOUR_NS + 1, Some(30));
    let tx = connection.unchecked_transaction().unwrap();
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: host_window.clone(),
            history_sequence: 11,
            record: correction,
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    let host_page = query_host_rollups_in(
        &tx,
        &host_query(vec![host_window.clone()]),
        ReadSnapshot::new(10, None),
    )
    .unwrap();
    assert_eq!(
        host_page.buckets[0].totals.as_ref().unwrap().metrics[0]
            .sum
            .as_deref(),
        Some("20")
    );
    let current_host = query_host_rollups_in(
        &tx,
        &host_query(vec![host_window]),
        ReadSnapshot::new(11, None),
    )
    .unwrap();
    assert_eq!(
        current_host.buckets[0].totals.as_ref().unwrap().metrics[0]
            .sum
            .as_deref(),
        Some("30")
    );
    tx.commit().unwrap();
}

#[test]
fn v2_e06_usage_moved_tombstone_rejects_stale_older_revision_replay() {
    let connection = setup();
    let old_bucket = bucket("UTC", "2030-03-10", 10 * DAY_NS, 11 * DAY_NS);
    let new_bucket = bucket("UTC", "2030-03-11", 11 * DAY_NS, 12 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", Some("session-a".into())).unwrap();
    let original = native(
        "harness.fixture",
        "moved-usage-event",
        10 * DAY_NS + 1,
        "session-a",
        Some(5),
    );
    let correction = usage_record(
        "harness.fixture",
        "moved-usage-event",
        1,
        11 * DAY_NS + 1,
        Some("session-a"),
        UsageEvidence::Native(UsageValues::new([Some(8), None, None, None, None, None])),
    );

    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: old_bucket.clone(),
            history_sequence: 1,
            record: original.clone(),
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    for (window, record) in [
        (old_bucket.clone(), correction.clone()),
        (new_bucket.clone(), correction.clone()),
    ] {
        apply_usage_rollup_in(
            &tx,
            &UsageRollupUpdate {
                scope: scope.clone(),
                bucket: window,
                history_sequence: 2,
                record,
            },
        )
        .unwrap();
    }
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    // Exact replay of the moved revision remains idempotent in the old bucket.
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: old_bucket.clone(),
            history_sequence: 3,
            record: correction,
        },
    )
    .unwrap();
    // Keep the stale replay last so an old implementation cannot erase its
    // resurrection with a later correction before the query below.
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: old_bucket.clone(),
            history_sequence: 3,
            record: original,
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let page = query_usage_rollups_in(
        &tx,
        &usage_query(scope, vec![old_bucket, new_bucket]),
        ReadSnapshot::new(3, None),
    )
    .unwrap();
    assert_eq!(page.buckets[0].totals.as_ref().unwrap().native.reports, 0);
    assert_eq!(
        page.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .coverage
            .details_expired,
        0
    );
    assert_eq!(
        page.buckets[1].totals.as_ref().unwrap().native.sums[0],
        Some(8)
    );
    tx.commit().unwrap();
}

#[test]
fn v2_e06_host_moved_tombstone_rejects_stale_older_revision_replay() {
    let connection = setup();
    let old_bucket = bucket("UTC", "2030-03-10T10", 10 * HOUR_NS, 11 * HOUR_NS);
    let new_bucket = bucket("UTC", "2030-03-10T11", 11 * HOUR_NS, 12 * HOUR_NS);
    let original = host_record("moved-host-event", 0, 10 * HOUR_NS + 1, Some(20));
    let correction = host_record("moved-host-event", 1, 11 * HOUR_NS + 1, Some(30));

    let tx = connection.unchecked_transaction().unwrap();
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: old_bucket.clone(),
            history_sequence: 1,
            record: original.clone(),
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    for window in [old_bucket.clone(), new_bucket.clone()] {
        apply_host_rollup_in(
            &tx,
            &HostRollupUpdate {
                source_id: "host.fixture".into(),
                bucket: window,
                history_sequence: 2,
                record: correction.clone(),
            },
        )
        .unwrap();
    }
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: old_bucket.clone(),
            history_sequence: 3,
            record: correction.clone(),
        },
    )
    .unwrap();
    // Keep the stale replay last so an old implementation cannot erase its
    // resurrection with a later correction before the query below.
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: old_bucket.clone(),
            history_sequence: 3,
            record: original,
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let page = query_host_rollups_in(
        &tx,
        &host_query(vec![old_bucket, new_bucket]),
        ReadSnapshot::new(3, None),
    )
    .unwrap();
    let old = page.buckets[0].totals.as_ref().unwrap();
    assert_eq!(old.sample_count, 0);
    assert_eq!(
        old.metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum,
        None
    );
    let new = page.buckets[1].totals.as_ref().unwrap();
    assert_eq!(
        new.metrics
            .iter()
            .find(|metric| metric.metric == HostMetric::Load1mMilli)
            .unwrap()
            .sum
            .as_deref(),
        Some("30")
    );
    tx.commit().unwrap();
}

#[test]
fn v2_e06_usage_tombstone_overflow_fails_closed_on_stale_replay() {
    let window = bucket("UTC", "2030-03-20", 20 * DAY_NS, 21 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", None).unwrap();
    let mut rollup = UsageRollup::new(window, scope).unwrap();
    let mut overflow_original = None;
    for index in 0..=TOMBSTONE_CAPACITY {
        let event = format!("tombstone-{index:05}");
        let original = native(
            "harness.fixture",
            &event,
            20 * DAY_NS + 1,
            "session-a",
            Some(1),
        );
        assert!(rollup.apply(original.clone()).unwrap());
        assert!(
            rollup
                .apply(usage_record(
                    "harness.fixture",
                    &event,
                    1,
                    21 * DAY_NS + 1,
                    Some("session-a"),
                    UsageEvidence::Native(UsageValues::new([
                        Some(2),
                        None,
                        None,
                        None,
                        None,
                        None,
                    ])),
                ))
                .unwrap()
        );
        if index == TOMBSTONE_CAPACITY {
            overflow_original = Some(original);
        }
    }

    assert!(!rollup.apply(overflow_original.unwrap()).unwrap());
    let totals = rollup.query();
    assert_eq!(totals.native.reports, 0);
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
}

#[test]
fn v2_e06_host_tombstone_overflow_fails_closed_on_stale_replay() {
    let window = bucket("UTC", "2030-03-20T10", 20 * HOUR_NS, 21 * HOUR_NS);
    let mut rollup = HostRollup::new("host.fixture", window).unwrap();
    let mut overflow_original = None;
    for index in 0..=TOMBSTONE_CAPACITY {
        let event = format!("tombstone-{index:05}");
        let original = host_record(&event, 0, 20 * HOUR_NS + 1, Some(1));
        assert!(rollup.apply(original.clone()).unwrap());
        assert!(
            rollup
                .apply(host_record(&event, 1, 21 * HOUR_NS + 1, Some(2)))
                .unwrap()
        );
        if index == TOMBSTONE_CAPACITY {
            overflow_original = Some(original);
        }
    }

    assert!(!rollup.apply(overflow_original.unwrap()).unwrap());
    let totals = rollup.query();
    assert_eq!(totals.sample_count, 0);
    assert!(
        totals
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection)
    );
}

#[test]
fn v2_e06_expiry_folds_exactly_once_and_marks_late_corrections_unverifiable() {
    let connection = setup();
    let usage_window = bucket("UTC", "2030-04-01", 4 * DAY_NS, 5 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", Some("session-a".into())).unwrap();
    let query = usage_query(scope.clone(), vec![usage_window.clone()]);
    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: usage_window.clone(),
            history_sequence: 1,
            record: native(
                "harness.fixture",
                "expiring",
                4 * DAY_NS + 10,
                "session-a",
                Some(9),
            ),
        },
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    assert_eq!(
        expire_usage_rollup_details_in(&tx, &scope, &usage_window, 2, 4 * DAY_NS + 20).unwrap(),
        1
    );
    assert_eq!(
        expire_usage_rollup_details_in(&tx, &scope, &usage_window, 3, 4 * DAY_NS + 20).unwrap(),
        0
    );
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    let pinned_before_expiry =
        query_usage_rollups_in(&tx, &query, ReadSnapshot::new(1, None)).unwrap();
    assert_eq!(
        pinned_before_expiry.buckets[0]
            .totals
            .as_ref()
            .unwrap()
            .native
            .sums[0],
        Some(9)
    );
    let after_expiry = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(2, None)).unwrap();
    let totals = after_expiry.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.native.sums[0], Some(9));
    assert_eq!(totals.coverage.details_expired, 1);
    assert_eq!(totals.coverage.details_retained, 0);
    tx.commit().unwrap();

    let tx = connection.unchecked_transaction().unwrap();
    apply_usage_rollup_in(
        &tx,
        &UsageRollupUpdate {
            scope: scope.clone(),
            bucket: usage_window.clone(),
            history_sequence: 4,
            record: usage_record(
                "harness.fixture",
                "expiring",
                1,
                4 * DAY_NS + 10,
                Some("session-a"),
                UsageEvidence::Native(UsageValues::new([Some(12), None, None, None, None, None])),
            ),
        },
    )
    .unwrap();
    tx.commit().unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    let late = query_usage_rollups_in(&tx, &query, ReadSnapshot::new(4, None)).unwrap();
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
    tx.commit().unwrap();

    let host_window = bucket("UTC", "2030-04-01T10", 10 * HOUR_NS, 11 * HOUR_NS);
    let tx = connection.unchecked_transaction().unwrap();
    apply_host_rollup_in(
        &tx,
        &HostRollupUpdate {
            source_id: "host.fixture".into(),
            bucket: host_window.clone(),
            history_sequence: 5,
            record: host_record("host-expiring", 0, 10 * HOUR_NS + 1, Some(20)),
        },
    )
    .unwrap();
    assert_eq!(
        expire_host_rollup_details_in(&tx, "host.fixture", &host_window, 6, 10 * HOUR_NS + 2)
            .unwrap(),
        1
    );
    assert_eq!(
        expire_host_rollup_details_in(&tx, "host.fixture", &host_window, 7, 10 * HOUR_NS + 2)
            .unwrap(),
        0
    );
    tx.commit().unwrap();
    let tx = connection.unchecked_transaction().unwrap();
    let hosts = query_host_rollups_in(
        &tx,
        &host_query(vec![host_window]),
        ReadSnapshot::new(7, None),
    )
    .unwrap();
    let totals = hosts.buckets[0].totals.as_ref().unwrap();
    assert_eq!(totals.sample_count, 1);
    assert_eq!(totals.coverage.details_expired, 1);
    let load = totals
        .metrics
        .iter()
        .find(|metric| metric.metric == HostMetric::Load1mMilli)
        .unwrap();
    assert_eq!(load.unit, "milli-load");
    assert_eq!(load.sample_count, 1);
    assert_eq!(load.min, Some(20));
    assert_eq!(load.max, Some(20));
    assert_eq!(load.sum.as_deref(), Some("20"));
    assert_eq!(totals.metrics.len(), HostMetric::ALL.len());
    tx.commit().unwrap();
}

#[test]
fn v2_e06_usage_detail_limit_accepts_bound_and_rejects_overflow_without_mutation() {
    let bound = usage_rollup::MAX_USAGE_ROLLUP_DETAILS;
    let window = bucket("UTC", "2030-05-01", 30 * DAY_NS, 31 * DAY_NS);
    let scope = UsageScope::new("harness.fixture", None).unwrap();
    let mut rollup = UsageRollup::new(window, scope).unwrap();
    for index in 0..bound {
        let event = format!("detail-{index:05}");
        assert!(
            rollup
                .apply(native(
                    "harness.fixture",
                    &event,
                    30 * DAY_NS + 1,
                    "session-a",
                    Some(1),
                ))
                .unwrap()
        );
    }
    let at_bound = rollup.query();
    assert_eq!(at_bound.native.reports, bound);
    assert_eq!(at_bound.native.sums[0], Some(bound as u128));
    assert_eq!(at_bound.coverage.details_retained, bound);
    let bound_coverage = at_bound.coverage.clone();

    let overflow = native(
        "harness.fixture",
        "detail-overflow",
        30 * DAY_NS + 1,
        "session-a",
        Some(1),
    );
    assert_eq!(
        rollup.apply(overflow),
        Err("usage rollup detail limit exceeded")
    );
    let after_overflow = rollup.query();
    assert_eq!(after_overflow.native.reports, bound);
    assert_eq!(after_overflow.native.sums[0], Some(bound as u128));
    assert_eq!(after_overflow.coverage, bound_coverage);
    assert!(after_overflow.coverage.complete);
    assert!(after_overflow.coverage.partial_reasons.is_empty());
    assert_eq!(after_overflow.coverage.details_retained, bound);
}

#[test]
fn v2_e06_host_detail_limit_accepts_bound_and_rejects_overflow_without_mutation() {
    let bound = host_rollup::MAX_HOST_ROLLUP_DETAILS;
    let window = bucket("UTC", "2030-05-01T10", 10 * HOUR_NS, 11 * HOUR_NS);
    let mut rollup = HostRollup::new("host.fixture", window).unwrap();
    for index in 0..bound {
        let event = format!("detail-{index:05}");
        assert!(
            rollup
                .apply(host_record(&event, 0, 10 * HOUR_NS + 1, Some(1)))
                .unwrap()
        );
    }
    let at_bound = rollup.query();
    assert_eq!(at_bound.sample_count, bound);
    assert_eq!(at_bound.coverage.details_retained, bound);
    let bound_coverage = at_bound.coverage.clone();

    assert_eq!(
        rollup.apply(host_record("detail-overflow", 0, 10 * HOUR_NS + 1, Some(1))),
        Err("host rollup detail limit exceeded")
    );
    let after_overflow = rollup.query();
    assert_eq!(after_overflow.sample_count, bound);
    assert_eq!(after_overflow.coverage, bound_coverage);
    assert!(after_overflow.coverage.complete);
    assert!(after_overflow.coverage.partial_reasons.is_empty());
    assert_eq!(after_overflow.coverage.details_retained, bound);
}

fn table_columns(connection: &Connection, table: &str) -> Vec<String> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}
