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
