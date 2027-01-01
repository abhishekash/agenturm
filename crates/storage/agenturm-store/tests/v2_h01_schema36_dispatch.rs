//! Focused H01 compatibility coverage for ordinary Store dispatch of
//! schema-36 compact stores.

use agenturm_kernel::{ExtensionId, ObservationPosition, ObservationQuery};
use agenturm_store::v2_receipts::AdmissionOutcome;
use agenturm_store::{
    CompactStore, ObservationBatch, ObservationIdentity, ObservationKind, Store, StoreError,
    StoredObservation, StoredScope,
};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SOURCE: &str = "fixture.h01-dispatch";
const SESSION: &str = "session-h01-dispatch";
const TURN: &str = "turn-h01-dispatch";
const WORKER: &str = "worker-h01-dispatch";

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
        let base = Path::new("/tmp/opencode/agenturm-v2-h01-dispatch-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn observation(
    event_id: &str,
    observed_at_unix_ns: u64,
    worker_id: Option<&str>,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(SESSION.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: Some(TURN.to_owned()),
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "h01-dispatch".to_owned(),
        },
    }
}

fn seed_compact(path: &Path, format_version: u8, observations: Vec<StoredObservation>) {
    let mut compact = match format_version {
        4 => CompactStore::create_fresh_v4(path),
        5 => CompactStore::create_fresh_v5(path),
        other => panic!("unsupported focused fixture format {other}"),
    }
    .expect("create compact schema-36 fixture");
    let batch = ObservationBatch::new_deterministic(SOURCE, None, "h01-cursor-1", observations)
        .expect("build deterministic anchored batch");
    let outcome = compact
        .admit_batch(&batch)
        .expect("admit compact fixture batch");
    assert!(
        matches!(outcome, AdmissionOutcome::Committed { .. }),
        "new compact fixture batch must commit"
    );
    drop(compact);
}

fn assert_page_invariants(page: &agenturm_kernel::ObservationPage, expected: &[&str]) {
    let event_ids: Vec<&str> = page
        .observations
        .iter()
        .map(|observation| observation.event_id.as_str())
        .collect();
    assert_eq!(event_ids, expected);
}

fn assert_open_reader(path: &Path) -> Store {
    let store = Store::open_read_only(path).expect("ordinary read-only open dispatches compact");
    let page = store
        .query_observations(&ObservationQuery::latest(10))
        .expect("bounded compact history through ordinary reader");
    assert_page_invariants(&page, &["event-1", "event-2"]);
    store
}

#[test]
fn schema36_compact_v4_dispatches_ordinary_open_and_bounded_reads() {
    let scratch = Scratch::new("compact-v4");
    let database = scratch.root.join("compact36.sqlite");
    seed_compact(
        &database,
        4,
        vec![
            observation("event-1", 10, Some(WORKER)),
            observation("event-2", 20, None),
        ],
    );

    let collector = Store::open_collector(&database).expect("open_collector dispatches compact");
    let writer = Store::open(&database).expect("Store::open dispatches compact");

    let page = writer
        .query_observations(&ObservationQuery::latest(1))
        .expect("bounded latest compact page through ordinary Store");
    assert_page_invariants(&page, &["event-2"]);
    assert!(page.has_more, "bounded page must expose older history");

    let older = writer
        .query_observations(&ObservationQuery {
            before: Some(ObservationPosition {
                observed_at_unix_ns: page.observations[0].observed_at_unix_ns,
                harness_id: page.observations[0].harness_id.as_str().to_owned(),
                event_id: page.observations[0].event_id.clone(),
                revision: page.observations[0].revision,
                snapshot_id: page.snapshot_id,
            }),
            snapshot_id: Some(page.snapshot_id),
            limit: 1,
            ..ObservationQuery::latest(1)
        })
        .expect("keyset compact page through ordinary Store");
    assert_page_invariants(&older, &["event-1"]);
    assert!(!older.has_more);

    let scoped_query = ObservationQuery {
        harness_id: Some(SOURCE.to_owned()),
        session_id: Some(SESSION.to_owned()),
        ..ObservationQuery::latest(10)
    };
    assert_page_invariants(
        &writer
            .query_turn_observations(&scoped_query, TURN)
            .expect("turn history dispatch"),
        &["event-1", "event-2"],
    );
    assert_page_invariants(
        &writer
            .query_worker_turn_observations(&scoped_query, TURN, Some(WORKER))
            .expect("worker turn history dispatch"),
        &["event-1"],
    );
    assert_page_invariants(
        &writer
            .query_worker_turn_observations(&scoped_query, TURN, None)
            .expect("absent worker turn history dispatch"),
        &["event-2"],
    );
    assert_page_invariants(
        &writer
            .query_worker_observations(&scoped_query, Some(WORKER))
            .expect("worker history dispatch"),
        &["event-1"],
    );
    assert_page_invariants(
        &writer
            .query_worker_observations(&scoped_query, None)
            .expect("absent worker history dispatch"),
        &["event-2"],
    );

    let filtered_query = scoped_query;
    let allowed = BTreeSet::from([ExtensionId::parse(SOURCE).expect("valid source")]);
    assert_page_invariants(
        &writer
            .query_observations_from_sources(&filtered_query, &allowed)
            .expect("source-allowlisted compact history dispatch"),
        &["event-1", "event-2"],
    );
    assert_eq!(
        writer
            .source_cursor(SOURCE)
            .expect("compact source cursor through ordinary Store")
            .as_deref(),
        Some("h01-cursor-1")
    );
    assert_eq!(
        writer
            .observations()
            .expect("compact raw history through ordinary Store")
            .into_iter()
            .map(|(_, observation)| observation.event_id)
            .collect::<Vec<_>>(),
        vec!["event-1", "event-2"]
    );

    drop(assert_open_reader(&database));

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        const CHILD_DATABASE: &str = "AGENTURM_TEST_H01_COMPACT_LEASE_DATABASE";
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "compact_lease_child_probe", "--nocapture"])
            .env(CHILD_DATABASE, &database)
            .output()
            .expect("spawn compact writer lease probe");
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
    }

    drop(writer);
    drop(collector);
    let reopened = Store::open(&database).expect("reopen compact after lease release");
    assert_page_invariants(
        &reopened
            .observation_page(10)
            .expect("observation_page dispatch after reopen"),
        &["event-1", "event-2"],
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_lease_child_probe() {
    let Some(database) = std::env::var_os("AGENTURM_TEST_H01_COMPACT_LEASE_DATABASE") else {
        return;
    };
    let database = PathBuf::from(database);
    let reader = Store::open_read_only(&database)
        .expect("read-only open dispatches while writer holds lease");
    assert_page_invariants(
        &reader
            .query_observations(&ObservationQuery::latest(10))
            .expect("read-only compact history while writer holds lease"),
        &["event-1", "event-2"],
    );
    assert!(matches!(
        Store::open(&database),
        Err(StoreError::WriterLease(_))
    ));
    assert!(matches!(
        Store::open_collector(&database),
        Err(StoreError::WriterLease(_))
    ));
}

#[test]
fn schema36_compact_v5_dispatches_ordinary_open_and_read_only() {
    let scratch = Scratch::new("compact-v5");
    let database = scratch.root.join("compact-v5.sqlite");
    seed_compact(
        &database,
        5,
        vec![
            observation("event-1", 10, Some(WORKER)),
            observation("event-2", 20, None),
        ],
    );

    let writer = Store::open(&database).expect("Store::open dispatches compact v5");
    assert_page_invariants(
        &writer
            .query_observations(&ObservationQuery::latest(10))
            .expect("compact v5 ordinary query"),
        &["event-1", "event-2"],
    );
    assert_page_invariants(
        &writer
            .query_worker_observations(
                &ObservationQuery {
                    harness_id: Some(SOURCE.to_owned()),
                    session_id: Some(SESSION.to_owned()),
                    ..ObservationQuery::latest(10)
                },
                None,
            )
            .expect("compact v5 absent-worker query"),
        &["event-2"],
    );
    drop(assert_open_reader(&database));
    drop(writer);
    drop(Store::open_collector(&database).expect("open_collector dispatches compact v5"));
}

#[test]
fn ordinary_open_keeps_unknown_and_malformed_schema36_fail_closed() {
    let scratch = Scratch::new("fail-closed");
    let unknown = scratch.root.join("unknown.sqlite");
    drop(Store::open(&unknown).expect("create legacy store before changing version"));
    {
        let connection = Connection::open(&unknown).expect("open fixture for version mutation");
        connection
            .pragma_update(None, "user_version", 37)
            .expect("set unknown schema version");
    }
    assert!(matches!(
        Store::open(&unknown),
        Err(StoreError::UnsupportedSchema(37))
    ));
    assert!(matches!(
        Store::open_collector(&unknown),
        Err(StoreError::UnsupportedSchema(37))
    ));
    assert!(matches!(
        Store::open_read_only(&unknown),
        Err(StoreError::UnsupportedSchema(37))
    ));

    let malformed = scratch.root.join("malformed.sqlite");
    seed_compact(&malformed, 4, vec![observation("event-1", 10, None)]);
    {
        let connection = Connection::open(&malformed).expect("open compact fixture for mutation");
        connection
            .execute(
                "UPDATE agenturm_store_meta SET value='agenturm.observation-store.v35'
                 WHERE key='storage_format'",
                [],
            )
            .expect("replace compact marker with legacy marker");
    }
    assert!(matches!(
        Store::open(&malformed),
        Err(StoreError::CompactStore(_))
    ));
    assert!(matches!(
        Store::open_collector(&malformed),
        Err(StoreError::CompactStore(_))
    ));
    assert!(matches!(
        Store::open_read_only(&malformed),
        Err(StoreError::CompactStore(_))
    ));
}

fn host_observation(event_id: &str, observed_at_unix_ns: u64) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Source,
            session_id: None,
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::HostSample(agenturm_kernel::HostSample {
            hostname: Some("h01-host".to_owned()),
            platform: None,
            boot_id: "12345678-1234-1234-1234-123456789abc".to_owned(),
            clock_ticks_per_second: Some(100),
            cpu: None,
            load_1m_milli: Some(0),
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: Some(1024),
            memory_available_bytes: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: vec![agenturm_kernel::HostProcess {
                pid: 42,
                parent_pid: Some(1),
                start_ticks: 10,
                runtime: agenturm_kernel::HostRuntime::Codex,
                state: None,
                resident_bytes: Some(4096),
                user_ticks: None,
                system_ticks: None,
                working_directory_name: Some("h01-project".to_owned()),
            }],
            processes_partial: false,
        }),
    }
}

#[test]
fn schema36_compact_host_history_dispatches_ordinary_open() {
    const HOST_SOURCE: &str = "host.h01-dispatch";
    let scratch = Scratch::new("compact-host-history");
    let database = scratch.root.join("compact-host.sqlite");
    let mut compact = CompactStore::create_fresh_v4(&database).expect("create compact fixture");
    let batch = ObservationBatch::new_deterministic(
        HOST_SOURCE,
        None,
        "host-cursor-1",
        vec![
            host_observation("host-1", 10),
            host_observation("host-2", 20),
        ],
    )
    .expect("build host batch");
    assert!(matches!(
        compact.admit_batch(&batch).expect("admit host batch"),
        AdmissionOutcome::Committed { .. }
    ));
    drop(compact);

    let store = Store::open(&database).expect("ordinary open dispatches compact host history");
    assert!(
        store
            .query_observations(&ObservationQuery::latest(10))
            .expect("ordinary query excludes host samples")
            .observations
            .is_empty()
    );
    let page = store
        .query_host_history(&ObservationQuery::latest(10), None)
        .expect("ordinary-open compact host history dispatch");
    assert_page_invariants(&page, &["host-1", "host-2"]);
    let agenturm_kernel::ObservationKind::HostSample(sample) = &page.observations[1].kind else {
        panic!("expected host sample observation");
    };
    assert_eq!(sample.hostname.as_deref(), Some("h01-host"));

    let allowed = BTreeSet::from([ExtensionId::parse(HOST_SOURCE).expect("valid host source")]);
    let granted = store
        .query_host_history(&ObservationQuery::latest(10), Some(&allowed))
        .expect("allowlisted compact host history dispatch");
    assert_page_invariants(&granted, &["host-1", "host-2"]);
    assert!(
        store
            .query_host_history(&ObservationQuery::latest(10), Some(&BTreeSet::new()))
            .expect("empty allowlist compact host history dispatch")
            .observations
            .is_empty()
    );
    drop(store);

    let reader = Store::open_read_only(&database).expect("read-only compact host history open");
    let read_page = reader
        .query_host_history(&ObservationQuery::latest(10), None)
        .expect("read-only compact host history dispatch");
    assert_page_invariants(&read_page, &["host-1", "host-2"]);
}

#[test]
fn schema36_compact_linked_traces_dispatch_through_ordinary_store() {
    let scratch = Scratch::new("compact-linked-traces");
    let database = scratch.root.join("compact-linked.sqlite");
    seed_compact(
        &database,
        4,
        vec![
            observation("event-1", 10, Some(WORKER)),
            observation("event-2", 20, None),
        ],
    );
    let store = Store::open(&database).expect("ordinary open dispatches compact linked traces");
    let query = ObservationQuery {
        harness_id: Some(SOURCE.to_owned()),
        session_id: Some(SESSION.to_owned()),
        ..ObservationQuery::latest(10)
    };
    let allowed = BTreeSet::from([
        ExtensionId::parse(SOURCE).expect("valid native source"),
        ExtensionId::parse("otlp.h01-dispatch").expect("valid telemetry source"),
    ]);
    for page in [
        store
            .query_linked_traces(&query)
            .expect("plain compact linked traces dispatch"),
        store
            .query_linked_traces_from_sources(&query, &allowed)
            .expect("allowlisted compact linked traces dispatch"),
        store
            .query_linked_turn_traces(&query, TURN, Some(WORKER))
            .expect("compact linked turn traces dispatch"),
        store
            .query_linked_turn_traces_from_sources(&query, TURN, None, &allowed)
            .expect("allowlisted compact linked turn traces dispatch"),
    ] {
        assert!(
            page.observations.is_empty(),
            "fixture has no linked OTLP spans"
        );
        assert!(!page.has_more);
    }
    let otlp_query = ObservationQuery {
        harness_id: Some("otlp.h01-dispatch".to_owned()),
        session_id: Some(SESSION.to_owned()),
        ..ObservationQuery::latest(10)
    };
    assert!(matches!(
        store.query_linked_traces(&otlp_query),
        Err(StoreError::Invalid(
            "linked traces require a harness source and session"
        ))
    ));
    let missing_session = ObservationQuery {
        harness_id: Some(SOURCE.to_owned()),
        session_id: None,
        ..ObservationQuery::latest(10)
    };
    assert!(matches!(
        store.query_linked_traces(&missing_session),
        Err(StoreError::Invalid(
            "linked traces require a harness source and session"
        ))
    ));
}

#[test]
fn schema36_compact_store_write_surfaces_fail_closed_with_typed_error() {
    use agenturm_store::{TelemetryBinding, TelemetryLogTextBinding};

    let scratch = Scratch::new("compact-write-guards");
    let database = scratch.root.join("compact-writes.sqlite");
    seed_compact(&database, 4, vec![observation("event-1", 10, Some(WORKER))]);
    let mut store = Store::open(&database).expect("ordinary open dispatches compact");
    let write_batch = ObservationBatch::new_deterministic(
        SOURCE,
        Some("h01-cursor-1".to_owned()),
        "h01-cursor-2",
        vec![observation("event-write", 20, None)],
    )
    .expect("build write-guard batch");
    let binding = TelemetryBinding {
        source_id: ExtensionId::parse("otlp.h01-dispatch").expect("valid telemetry source"),
        native_source_id: None,
    };
    let log_binding = TelemetryLogTextBinding::from(&binding);

    assert!(matches!(
        store.commit_batch(&write_batch),
        Err(StoreError::CompactStore(_))
    ));
    assert!(matches!(
        store.commit_push_export(&write_batch),
        Err(StoreError::CompactStore(_))
    ));
    assert!(matches!(
        store.commit_telemetry_batch(&write_batch, &binding, &[]),
        Err(StoreError::CompactStore(_))
    ));
    assert!(matches!(
        store.commit_telemetry_log_batch(&write_batch, &log_binding, &[]),
        Err(StoreError::CompactStore(_))
    ));
    assert_eq!(
        store.source_cursor(SOURCE).expect("cursor remains intact"),
        Some("h01-cursor-1".to_owned())
    );
    assert_eq!(
        store.observations().expect("history remains intact").len(),
        1
    );
}

#[test]
fn schema36_compact_observations_pages_through_multiple_snapshot_pages() {
    const BATCH_EVENTS: usize = 2_048;
    const TOTAL: usize = 16_384 + 1;
    const ZERO_NS: u64 = 1_000_000;

    let scratch = Scratch::new("compact-multipage");
    let database = scratch.root.join("compact-multipage.sqlite");
    let mut compact = CompactStore::create_fresh_v4(&database).expect("create compact fixture");
    let mut expected_ids = Vec::with_capacity(TOTAL);
    let mut previous_cursor: Option<String> = None;
    let mut inserted = 0usize;
    let mut batch_index = 0usize;
    while inserted < TOTAL {
        let count = BATCH_EVENTS.min(TOTAL - inserted);
        let observations = (0..count)
            .map(|offset| {
                let index = inserted + offset;
                let event_id = format!("event-{index:05}");
                expected_ids.push(event_id.clone());
                observation(&event_id, ZERO_NS + index as u64, None)
            })
            .collect();
        let next_cursor = format!("h01-cursor-{batch_index}");
        let batch = ObservationBatch::new_deterministic(
            SOURCE,
            previous_cursor,
            &next_cursor,
            observations,
        )
        .expect("build paged synthetic batch");
        assert!(matches!(
            compact
                .admit_batch(&batch)
                .expect("admit paged synthetic batch"),
            AdmissionOutcome::Committed { .. }
        ));
        previous_cursor = Some(next_cursor);
        inserted += count;
        batch_index += 1;
    }
    drop(compact);

    let store =
        Store::open(&database).expect("ordinary open dispatches compact multi-page history");
    let rows = store
        .observations()
        .expect("multi-page compact observations dispatch");
    assert_eq!(rows.len(), TOTAL);
    assert!(rows.iter().all(|(source_id, _)| source_id == SOURCE));
    let actual_ids: Vec<&str> = rows.iter().map(|(_, row)| row.event_id.as_str()).collect();
    let expected_ids: Vec<&str> = expected_ids.iter().map(String::as_str).collect();
    assert_eq!(actual_ids, expected_ids);
}
