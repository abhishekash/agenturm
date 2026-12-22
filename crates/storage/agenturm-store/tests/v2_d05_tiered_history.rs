//! Synthetic qualification for D05 tiered history reads.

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
#[path = "../src/tiered_history.rs"]
mod tiered_history;
#[path = "../src/v2_kind.rs"]
mod v2_kind;
#[path = "../src/v5_locator_index.rs"]
mod v5_locator_index;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPosition,
    ReadSnapshot,
};
use evidence_blocks::{
    EvidenceOwner, EvidenceRecord, insert_prepared_evidence_records_in, prepare_evidence_records,
    read_evidence_block_by_id_in,
};
use evidence_envelope::EvidenceEnvelopeV4;
use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tiered_history::{
    Coverage, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryQuery, query_in, query_v5_in,
};

const DOMAIN: &str = "d05-test-domain";
const WORKER_A: &str = "worker-a";
const WORKER_B: &str = "worker-b";
const TURN_A: &str = "turn-a";
const SNAPSHOT: u64 = 20;
static UNIQUE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        Self(root.join(format!(
            "agenturm-v2-d05-{}-{}.sqlite",
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_extension("sqlite-wal"));
        let _ = fs::remove_file(self.0.with_extension("sqlite-shm"));
    }
}

fn owner(source: &str, session: &str) -> EvidenceOwner {
    EvidenceOwner::new(source, Some(session.to_owned()), DOMAIN).expect("valid synthetic owner")
}

fn database() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic D05 database");
    install_schema(&connection);
    add_source(&connection, 1, "harness.alpha", 1, "session-a");
    connection
}

fn database_at(path: &Path) -> Connection {
    let connection = Connection::open(path).expect("open file-backed synthetic D05 database");
    connection
        .execute_batch("PRAGMA journal_mode=WAL;")
        .expect("enable WAL for concurrent synthetic read");
    install_schema(&connection);
    add_source(&connection, 1, "harness.alpha", 1, "session-a");
    connection
}

fn install_schema(connection: &Connection) {
    connection
        .execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE agenturm_v2_source_keys (
                 source_key INTEGER PRIMARY KEY,
                 source_id BLOB NOT NULL UNIQUE
             );
             CREATE TABLE agenturm_v2_session_keys (
                 session_key INTEGER PRIMARY KEY,
                 source_key INTEGER NOT NULL,
                 session_id BLOB NOT NULL,
                 UNIQUE(source_key, session_id)
             );
             CREATE TABLE agenturm_history_batches (
                 sequence INTEGER PRIMARY KEY,
                 request_id TEXT NOT NULL UNIQUE
             );
             CREATE TABLE agenturm_ingest_receipts (
                 request_id TEXT PRIMARY KEY NOT NULL,
                 source_id TEXT NOT NULL
             );
             CREATE TABLE agenturm_observations (
                 source_key INTEGER NOT NULL,
                 event_id TEXT NOT NULL COLLATE BINARY,
                 revision INTEGER NOT NULL,
                 history_sequence INTEGER NOT NULL,
                 event_digest BLOB NOT NULL,
                 scope TEXT NOT NULL,
                 session_key INTEGER,
                 worker_id TEXT,
                 turn_id TEXT,
                 operation_id TEXT,
                 observed_at_unix_ns INTEGER NOT NULL,
                 kind_json TEXT NOT NULL,
                 kind_code INTEGER NOT NULL,
                 state_code INTEGER,
                 PRIMARY KEY(source_key, event_id, revision)
             );",
        )
        .expect("install synthetic compact schema");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install D02 evidence schema");
    connection
        .execute_batch(evidence_locator::SCHEMA_FRAGMENT)
        .expect("install v4 locator schema");
    connection
        .execute_batch(
            "CREATE TABLE agenturm_store_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );
             CREATE TABLE agenturm_retention_state (
                 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                 cutoff_unix_ns INTEGER NOT NULL,
                 snapshot_offset INTEGER NOT NULL,
                 minimum_snapshot_id INTEGER NOT NULL
             );
             INSERT INTO agenturm_store_meta(key, value)
                 VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef');
             INSERT INTO agenturm_retention_state
                 (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
                 VALUES (1, 0, 0, 0);",
        )
        .expect("install synthetic snapshot metadata");
}

fn add_source(
    connection: &Connection,
    source_key: i64,
    source: &str,
    session_key: i64,
    session: &str,
) {
    connection
        .execute(
            "INSERT INTO agenturm_v2_source_keys(source_key, source_id) VALUES (?1, ?2)",
            params![source_key, source.as_bytes()],
        )
        .expect("insert source key");
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
             VALUES (?1, ?2, ?3)",
            params![session_key, source_key, session.as_bytes()],
        )
        .expect("insert session key");
}

#[allow(clippy::too_many_arguments)]
fn seed(
    connection: &Connection,
    source_key: i64,
    source: &str,
    session_key: i64,
    session: &str,
    event_id: &str,
    revision: u32,
    sequence: i64,
    time: u64,
    worker: Option<&str>,
    turn: Option<&str>,
    category: &str,
) {
    let kind = ObservationKind::Activity {
        category: category.to_owned(),
    };
    let kind_json = serde_json::to_string(&kind).expect("serialize synthetic kind");
    let event_digest: [u8; 32] =
        std::array::from_fn(|index| (sequence as u8).wrapping_add(index as u8));
    let request_id = format!("request-{sequence}");
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_ingest_receipts(request_id,source_id)
             VALUES (?1,?2)",
            params![request_id, source],
        )
        .expect("insert synthetic receipt source");
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_history_batches(sequence,request_id)
             VALUES (?1,?2)",
            params![sequence, request_id],
        )
        .expect("insert history sequence");
    connection
        .execute(
            "INSERT INTO agenturm_observations
             (source_key,event_id,revision,history_sequence,event_digest,scope,session_key,
              worker_id,turn_id,operation_id,observed_at_unix_ns,kind_json,kind_code,state_code)
             VALUES (?1,?2,?3,?4,?5,'session',?6,?7,?8,NULL,?9,?10,1,NULL)",
            params![
                source_key,
                event_id,
                i64::from(revision),
                sequence,
                event_digest.as_slice(),
                session_key,
                worker,
                turn,
                i64::try_from(time).expect("fixture timestamp fits SQLite"),
                kind_json,
            ],
        )
        .expect("insert hot observation");
    connection
        .execute(
            "INSERT INTO agenturm_v4_observation_locators
             (source_key,session_id,event_id,revision,history_sequence,event_digest,
              operation_id,observed_at_unix_ns,worker_id,turn_id,state,block_id,
              record_ordinal,record_digest)
             VALUES (?1,?2,?3,?4,?5,?6,NULL,?7,?8,?9,'hot',NULL,NULL,NULL)",
            params![
                source_key,
                session,
                event_id,
                i64::from(revision),
                sequence,
                event_digest.as_slice(),
                i64::try_from(time).expect("fixture timestamp fits SQLite"),
                worker,
                turn,
            ],
        )
        .expect("insert hot locator");
}

fn observation(
    source: &str,
    event_id: &str,
    revision: u32,
    time: u64,
    category: &str,
    worker: Option<&str>,
    turn: Option<&str>,
) -> Observation {
    Observation {
        harness_id: ExtensionId::parse(source.to_owned()).expect("valid fixture source"),
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: agenturm_kernel::ObservationScope::Session,
            session_id: Some("session-a".to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: None,
        },
        observed_at_unix_ns: time,
        kind: ObservationKind::Activity {
            category: category.to_owned(),
        },
    }
}

type ArchiveInputRow = (
    i64,
    Vec<u8>,
    i64,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    String,
);

fn archive(connection: &Connection, events: &[(&str, u32)]) {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin synthetic compaction");
    let block_owner = owner("harness.alpha", "session-a");
    let mut envelopes = Vec::new();
    let mut locators = Vec::new();
    for (event_id, revision) in events {
        let row: ArchiveInputRow = transaction
            .query_row(
                "SELECT o.history_sequence,o.event_digest,o.observed_at_unix_ns,
                            o.worker_id,o.source_key,o.turn_id,o.operation_id,o.kind_json
                     FROM agenturm_observations AS o
                     WHERE o.source_key=1 AND o.event_id=?1 AND o.revision=?2",
                params![event_id, i64::from(*revision)],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .expect("read exact hot archive input");
        let event_digest: [u8; 32] = row.1.try_into().expect("32-byte event digest");
        let envelope = EvidenceEnvelopeV4 {
            history_sequence: u64::try_from(row.0).expect("positive sequence"),
            observed_at_unix_ns: u64::try_from(row.2).expect("nonnegative time"),
            event_id: (*event_id).to_owned(),
            revision: *revision,
            event_digest,
            worker_id: row.3,
            turn_id: row.5,
            operation_id: row.6,
            payload: row.7.into_bytes(),
        };
        let encoded = envelope.encode().expect("encode exact v4 envelope");
        envelopes.push(encoded.clone());
        locators.push((row.4, row.0, event_digest, row.2));
    }
    let records = envelopes
        .iter()
        .zip(events)
        .zip(locators.iter())
        .map(|((bytes, _), (_, _, _, timestamp))| {
            EvidenceRecord::new(
                block_owner.clone(),
                u64::try_from(*timestamp).expect("nonnegative time"),
                bytes.clone(),
            )
        })
        .collect::<Vec<_>>();
    let prepared = prepare_evidence_records(&records, 1000).expect("prepare synthetic block");
    let archived =
        insert_prepared_evidence_records_in(&transaction, prepared).expect("write synthetic block");
    for (assignment, ((event_id, revision), encoded)) in archived
        .assignments
        .iter()
        .zip(events.iter().zip(envelopes.iter()))
    {
        transaction
            .execute(
                "UPDATE agenturm_v4_observation_locators
                 SET state='archive',block_id=?4,record_ordinal=?5,record_digest=?6
                 WHERE source_key=1 AND event_id=?1 AND revision=?2 AND state='hot'",
                params![
                    event_id,
                    i64::from(*revision),
                    1,
                    assignment.block_id,
                    i64::try_from(assignment.slot).expect("small slot"),
                    evidence_locator::record_digest_for_envelope(encoded).as_slice(),
                ],
            )
            .expect("point locator at exact assigned block slot");
        transaction
            .execute(
                "DELETE FROM agenturm_observations
                 WHERE source_key=1 AND event_id=?1 AND revision=?2",
                params![event_id, i64::from(*revision)],
            )
            .expect("remove compacted hot copy");
    }
    transaction.commit().expect("commit synthetic compaction");
}

fn request<'a>(
    owners: &'a [EvidenceOwner],
    limit: usize,
    before: Option<&'a ObservationPosition>,
) -> TieredHistoryQuery<'a> {
    TieredHistoryQuery {
        limit,
        snapshot_id: None,
        source_id: None,
        session_id: None,
        turn_id: None,
        worker_filter: None,
        before,
        authorized_owners: owners,
        latest_revision_only: false,
        budgets: ReadBudgets::default(),
    }
}

fn page<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    let transaction = connection
        .unchecked_transaction()
        .expect("begin one synthetic compact snapshot");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
        history_watermark: i64::try_from(SNAPSHOT).expect("small snapshot"),
    };
    let result = query_in(&transaction, query, resolved, project).expect("read tiered page");
    transaction.commit().expect("finish compact read");
    result
}

fn page_v5<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    page_v5_at(connection, query, SNAPSHOT as i64, project)
}

fn page_v5_at<F>(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
    watermark: i64,
    project: F,
) -> tiered_history::TieredHistoryResult
where
    F: Fn(&Observation) -> bool,
{
    let transaction = connection
        .unchecked_transaction()
        .expect("begin one synthetic V5 compact snapshot");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(u64::try_from(watermark).expect("positive snapshot"), None),
        history_watermark: watermark,
    };
    let result = query_v5_in(&transaction, query, resolved, project).expect("read V5 tiered page");
    transaction.commit().expect("finish V5 compact read");
    result
}

fn ids(result: &tiered_history::TieredHistoryResult) -> Vec<(String, String, u32)> {
    result
        .page
        .observations
        .iter()
        .map(|row| {
            (
                row.harness_id.as_str().to_owned(),
                row.event_id.clone(),
                row.revision,
            )
        })
        .collect()
}

#[test]
fn v2_d05_boundary() {
    let connection = database();
    for (event, time, sequence) in [("new-hot", 50, 1), ("cold-a", 40, 2), ("newer-hot", 30, 3)] {
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            event,
            0,
            sequence,
            time,
            Some(WORKER_A),
            Some(TURN_A),
            event,
        );
    }
    archive(&connection, &[("cold-a", 0)]);
    let owners = [owner("harness.alpha", "session-a")];
    let first = page(&connection, &request(&owners, 2, None), |_| true);
    assert_eq!(
        ids(&first),
        vec![
            ("harness.alpha".into(), "cold-a".into(), 0),
            ("harness.alpha".into(), "new-hot".into(), 0),
        ]
    );
    assert!(first.page.has_more);
    let before = first.page.older_position().expect("page cursor");
    let second = page(&connection, &request(&owners, 2, Some(&before)), |_| true);
    assert_eq!(
        ids(&second),
        vec![("harness.alpha".into(), "newer-hot".into(), 0)]
    );
    assert!(!second.page.has_more);
}

#[test]
fn v2_d05_hot_rows_require_exact_authorized_session_and_keep_cursor() {
    let connection = database();
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
             VALUES (2, 1, ?1)",
            [b"session-b".as_slice()],
        )
        .expect("insert unauthorized hot session");
    seed(
        &connection,
        1,
        "harness.alpha",
        2,
        "session-b",
        "unauthorized-hot",
        0,
        1,
        50,
        Some(WORKER_A),
        Some(TURN_A),
        "unauthorized",
    );
    for (event, time, sequence) in [("authorized-new", 40, 2), ("authorized-old", 30, 3)] {
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            event,
            0,
            sequence,
            time,
            Some(WORKER_A),
            Some(TURN_A),
            event,
        );
    }

    let owners = [owner("harness.alpha", "session-a")];
    let first = page(&connection, &request(&owners, 1, None), |_| true);
    assert_eq!(
        ids(&first),
        vec![("harness.alpha".into(), "authorized-new".into(), 0)]
    );
    assert!(first.page.has_more);

    let before = first.page.older_position().expect("page cursor");
    let second = page(&connection, &request(&owners, 1, Some(&before)), |_| true);
    assert_eq!(
        ids(&second),
        vec![("harness.alpha".into(), "authorized-old".into(), 0)]
    );
    assert!(!second.page.has_more);
}

#[test]
fn v2_d05_ties() {
    let connection = database();
    add_source(&connection, 2, "harness.beta", 2, "session-b");
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "same",
        1,
        1,
        100,
        Some(WORKER_A),
        Some(TURN_A),
        "alpha",
    );
    seed(
        &connection,
        2,
        "harness.beta",
        2,
        "session-b",
        "same",
        1,
        2,
        100,
        Some(WORKER_A),
        Some(TURN_A),
        "beta",
    );
    archive(&connection, &[("same", 1)]);
    let owners = [
        owner("harness.alpha", "session-a"),
        owner("harness.beta", "session-b"),
    ];
    let result = page(&connection, &request(&owners, 10, None), |_| true);
    assert_eq!(
        ids(&result),
        vec![
            ("harness.alpha".into(), "same".into(), 1),
            ("harness.beta".into(), "same".into(), 1),
        ]
    );
}

#[test]
fn v2_d05_v5_tie_order_uses_source_id_bytes_not_source_keys() {
    let connection = Connection::open_in_memory().expect("open reversed-key synthetic database");
    install_schema(&connection);
    add_source(&connection, 2, "harness.alpha", 1, "session-a");
    add_source(&connection, 1, "harness.beta", 2, "session-b");
    let alpha_key: i64 = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
            [b"harness.alpha".as_slice()],
            |row| row.get(0),
        )
        .expect("read alpha source key");
    let beta_key: i64 = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
            [b"harness.beta".as_slice()],
            |row| row.get(0),
        )
        .expect("read beta source key");
    assert_eq!((alpha_key, beta_key), (2, 1));
    for (source_key, source, session_key, session, event, sequence) in [
        (2, "harness.alpha", 1, "session-a", "aaa", 1),
        (2, "harness.alpha", 1, "session-a", "zzz", 2),
        (1, "harness.beta", 2, "session-b", "aaa", 3),
        (1, "harness.beta", 2, "session-b", "zzz", 4),
    ] {
        seed(
            &connection,
            source_key,
            source,
            session_key,
            session,
            event,
            0,
            sequence,
            100,
            Some(WORKER_A),
            Some(TURN_A),
            event,
        );
    }
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [
        owner("harness.beta", "session-b"),
        owner("harness.alpha", "session-a"),
    ];
    let mut query = request(&owners, 10, None);
    query.budgets.max_locator_work_units = Some(10_000);
    query.budgets.max_vm_steps = Some(100_000);
    query.budgets.max_pager_page_acquisitions = Some(100_000);
    let all = page_v5(&connection, &query, |_| true);
    assert!(matches!(all.coverage, Coverage::Complete));
    let expected = vec![
        ("harness.alpha".into(), "aaa".into(), 0),
        ("harness.alpha".into(), "zzz".into(), 0),
        ("harness.beta".into(), "aaa".into(), 0),
        ("harness.beta".into(), "zzz".into(), 0),
    ];
    assert_eq!(
        ids(&all),
        expected,
        "equal timestamps order by source-ID bytes, then event-ID bytes, not source-key or owner order"
    );
    for pair in all.page.observations.windows(2) {
        assert!(
            pair[0].harness_id.as_str().as_bytes() <= pair[1].harness_id.as_str().as_bytes(),
            "source-ID byte order must be ascending across the tie"
        );
    }

    let mut cursor: Option<ObservationPosition> = None;
    let mut page_order = Vec::new();
    for page_index in 0..4 {
        let mut page_query = request(&owners, 1, cursor.as_ref());
        page_query.budgets.max_locator_work_units = Some(10_000);
        page_query.budgets.max_vm_steps = Some(100_000);
        page_query.budgets.max_pager_page_acquisitions = Some(100_000);
        let page = page_v5(&connection, &page_query, |_| true);
        assert!(matches!(page.coverage, Coverage::Complete));
        assert_eq!(page.page.snapshot_id, ReadSnapshot::new(SNAPSHOT, None));
        assert_eq!(page.page.observations.len(), 1);
        let observation = &page.page.observations[0];
        page_order.push((
            observation.harness_id.as_str().to_owned(),
            observation.event_id.clone(),
            observation.revision,
        ));
        if page.page.has_more {
            let next = page.page.older_position().expect("bounded page cursor");
            assert_eq!(next.snapshot_id, page.page.snapshot_id);
            cursor = Some(next);
        } else {
            assert_eq!(page_index, 3, "the tie must resume across all four keys");
            assert!(cursor.is_some());
        }
    }
    page_order.reverse();
    assert_eq!(
        page_order, expected,
        "cursor pagination across the source-ID tie has no duplicates or omissions"
    );
}

#[test]
fn v2_d05_worker() {
    let connection = database();
    add_source(&connection, 2, "harness.denied", 2, "session-a");
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "accepted",
        0,
        1,
        20,
        Some(WORKER_A),
        Some(TURN_A),
        "wanted",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "wrong-worker",
        0,
        2,
        30,
        Some(WORKER_B),
        Some(TURN_A),
        "wanted",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "wrong-turn",
        0,
        3,
        40,
        Some(WORKER_A),
        Some("turn-b"),
        "wanted",
    );
    seed(
        &connection,
        2,
        "harness.denied",
        2,
        "session-a",
        "foreign",
        0,
        4,
        50,
        Some(WORKER_A),
        Some(TURN_A),
        "wanted",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "projected-out",
        0,
        5,
        60,
        Some(WORKER_A),
        Some(TURN_A),
        "not-wanted",
    );
    archive(
        &connection,
        &[
            ("accepted", 0),
            ("wrong-worker", 0),
            ("wrong-turn", 0),
            ("projected-out", 0),
        ],
    );
    let owners = [owner("harness.alpha", "session-a")];
    let query = TieredHistoryQuery {
        limit: 10,
        snapshot_id: None,
        source_id: Some("harness.alpha"),
        session_id: Some("session-a"),
        turn_id: Some(TURN_A),
        worker_filter: Some(Some(WORKER_A)),
        before: None,
        authorized_owners: &owners,
        latest_revision_only: false,
        budgets: ReadBudgets::default(),
    };
    let result = page(
        &connection,
        &query,
        |row| matches!(&row.kind, ObservationKind::Activity { category } if category == "wanted"),
    );
    assert_eq!(
        ids(&result),
        vec![("harness.alpha".into(), "accepted".into(), 0)]
    );

    let mut unmatched_worker = query;
    unmatched_worker.worker_filter = Some(Some("worker-c"));
    let no_match = page(&connection, &unmatched_worker, |_| true);
    assert!(no_match.page.observations.is_empty());
    assert_eq!(
        no_match.work.block_reads, 0,
        "an out-of-scope archived candidate must not cause a block read"
    );
    let wrong_domain = [EvidenceOwner::new(
        "harness.alpha",
        Some("session-a".to_owned()),
        "other-domain",
    )
    .expect("valid synthetic but unauthorized owner")];
    let mut inaccessible = request(&wrong_domain, 10, None);
    inaccessible.worker_filter = Some(Some(WORKER_A));
    let denied = page(&connection, &inaccessible, |_| true);
    assert!(denied.page.observations.is_empty());
    assert_eq!(
        denied.work.block_reads, 0,
        "an access-domain mismatch is filtered before frame decode"
    );
}

#[test]
fn v2_d05_concurrent() {
    let scratch = Scratch::new();
    let connection = database_at(scratch.path());
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "relocated",
        0,
        1,
        20,
        Some(WORKER_A),
        Some(TURN_A),
        "stable",
    );
    let transaction = connection
        .unchecked_transaction()
        .expect("open pinned D05 read");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
        history_watermark: SNAPSHOT as i64,
    };
    let owners = [owner("harness.alpha", "session-a")];
    let query = request(&owners, 2, None);
    let before = query_in(&transaction, &query, resolved, |_| true).expect("read hot snapshot");
    let writer = Connection::open(scratch.path()).expect("open concurrent relocation writer");
    archive(&writer, &[("relocated", 0)]);
    let after = query_in(&transaction, &query, resolved, |_| true)
        .expect("same read fence survives hot-to-cold relocation");
    assert_eq!(before, after);
    transaction.commit().expect("finish pinned D05 read");
    drop(writer);
}

#[test]
fn v2_d05_bounded() {
    let connection = database();
    for index in 0_u32..4 {
        let event = format!("cold-{index}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event,
            0,
            i64::from(index + 1),
            u64::from(index + 1),
            Some(WORKER_A),
            Some(TURN_A),
            &event,
        );
        archive(&connection, &[(&event, 0)]);
    }
    let owners = [owner("harness.alpha", "session-a")];
    let mut bounded = request(&owners, 10, None);
    bounded.budgets = ReadBudgets {
        max_decoded_records: 2,
        max_decoded_bytes: 4096,
        max_block_reads: 2,
        max_candidate_keys: 100,
        max_locator_work_units: None,
        max_vm_steps: None,
        max_pager_page_acquisitions: None,
    };
    let result = page(&connection, &bounded, |_| true);
    assert!(result.work.decoded_records <= 2);
    assert!(result.work.decoded_bytes <= 4096);
    assert!(result.work.block_reads <= 2);
    assert!(result.page.has_more);
    assert!(!result.page.observations.is_empty());

    let mut no_row_budget = request(&owners, 10, None);
    no_row_budget.budgets = ReadBudgets {
        max_decoded_records: 0,
        max_decoded_bytes: 0,
        max_block_reads: 0,
        max_candidate_keys: 100,
        max_locator_work_units: None,
        max_vm_steps: None,
        max_pager_page_acquisitions: None,
    };
    let incomplete = page(&connection, &no_row_budget, |_| true);
    assert!(incomplete.page.observations.is_empty());
    assert!(incomplete.page.has_more);
    assert!(matches!(
        incomplete.coverage,
        Coverage::Incomplete {
            snapshot_id,
            before: None
        } if snapshot_id == ReadSnapshot::new(SNAPSHOT, None)
    ));
    assert_eq!(incomplete.work.block_reads, 0);
}

#[test]
fn v2_d05_v5_indexed_stream_preserves_order_and_reports_bounded_work() {
    let connection = database();
    add_source(&connection, 2, "harness.beta", 2, "session-b");
    for (source_key, source, session_key, session, event, time, sequence, worker) in [
        (
            1,
            "harness.alpha",
            1,
            "session-a",
            "alpha-old",
            10,
            1,
            WORKER_A,
        ),
        (
            1,
            "harness.alpha",
            1,
            "session-a",
            "alpha-new",
            20,
            2,
            WORKER_A,
        ),
        (
            2,
            "harness.beta",
            2,
            "session-b",
            "beta-old",
            10,
            3,
            WORKER_B,
        ),
        (
            2,
            "harness.beta",
            2,
            "session-b",
            "beta-new",
            20,
            4,
            WORKER_A,
        ),
    ] {
        seed(
            &connection,
            source_key,
            source,
            session_key,
            session,
            event,
            0,
            sequence,
            time,
            Some(worker),
            Some(TURN_A),
            event,
        );
    }
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "alpha-revision",
        0,
        5,
        12,
        Some(WORKER_A),
        Some(TURN_A),
        "alpha-revision-old",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "alpha-revision",
        1,
        6,
        13,
        Some(WORKER_A),
        Some(TURN_A),
        "alpha-revision-new",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "alpha-archived",
        0,
        7,
        15,
        Some(WORKER_B),
        Some(TURN_A),
        "alpha-archived",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "alpha-after-snapshot",
        0,
        21,
        100,
        Some(WORKER_A),
        Some(TURN_A),
        "alpha-after-snapshot",
    );
    archive(&connection, &[("alpha-archived", 0)]);
    let owners = [
        owner("harness.alpha", "session-a"),
        owner("harness.beta", "session-b"),
    ];
    let mut query = request(&owners, 10, None);
    query.budgets.max_locator_work_units = Some(10_000);
    query.budgets.max_vm_steps = Some(100_000);
    query.budgets.max_pager_page_acquisitions = Some(100_000);
    let v4 = page(&connection, &query, |_| true);

    let cursor_observation = &v4.page.observations[3];
    let cursor = ObservationPosition {
        observed_at_unix_ns: cursor_observation.observed_at_unix_ns,
        harness_id: cursor_observation.harness_id.as_str().to_owned(),
        event_id: cursor_observation.event_id.clone(),
        revision: cursor_observation.revision,
        snapshot_id: v4.page.snapshot_id,
    };
    let cursor_query = request(&owners, 10, Some(&cursor));
    let v4_cursor = page(&connection, &cursor_query, |_| true);

    let mut latest_query = request(&owners, 10, None);
    latest_query.latest_revision_only = true;
    let v4_latest = page(&connection, &latest_query, |_| true);

    let mut filtered_query = request(&owners, 10, None);
    filtered_query.worker_filter = Some(Some(WORKER_B));
    filtered_query.turn_id = Some(TURN_A);
    let v4_filtered = page(&connection, &filtered_query, |_| true);

    let wrong_domain_owner = [EvidenceOwner::new(
        "harness.alpha",
        Some("session-a".to_owned()),
        "other-domain",
    )
    .expect("valid non-authorizing owner")];
    let mut private_query = request(&wrong_domain_owner, 10, None);
    private_query.worker_filter = Some(Some(WORKER_B));
    let v4_private = page(&connection, &private_query, |_| true);

    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    assert!(
        evidence_locator::validate_schema(&connection).is_err(),
        "the exact V4 validator must reject V5's composed index contract"
    );
    let transaction = connection
        .unchecked_transaction()
        .expect("begin one synthetic V5 snapshot for the V4 reader guard");
    let resolved = ResolvedCompactSnapshot {
        snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
        history_watermark: i64::try_from(SNAPSHOT).expect("small snapshot"),
    };
    let error = query_in(&transaction, &query, resolved, |_| true)
        .expect_err("the unbudgeted V4 reader must reject a V5 schema");
    assert!(matches!(
        error,
        tiered_history::TieredHistoryError::Invalid(_)
    ));
    transaction.commit().expect("finish V5 reader guard read");
    let v5 = page_v5(&connection, &query, |_| true);
    assert_eq!(ids(&v4), ids(&v5));
    assert!(
        !ids(&v5)
            .iter()
            .any(|(_, event_id, _)| event_id == "alpha-after-snapshot"),
        "V5 streams must honor the resolved history watermark"
    );
    assert_eq!(
        v5.work.locator_work_units,
        v5.work.locator_visits + v5.work.latest_revision_probes + v5.work.revalidation_probes
    );
    assert!(matches!(v5.coverage, Coverage::Complete));

    let mut cursor_query_v5 = request(&owners, 10, Some(&cursor));
    cursor_query_v5.budgets.max_locator_work_units = Some(10_000);
    cursor_query_v5.budgets.max_vm_steps = Some(100_000);
    cursor_query_v5.budgets.max_pager_page_acquisitions = Some(100_000);
    let v5_cursor = page_v5(&connection, &cursor_query_v5, |_| true);
    assert_eq!(ids(&v4_cursor), ids(&v5_cursor), "exclusive cursor parity");

    let mut latest_query_v5 = request(&owners, 10, None);
    latest_query_v5.latest_revision_only = true;
    latest_query_v5.budgets.max_locator_work_units = Some(10_000);
    latest_query_v5.budgets.max_vm_steps = Some(100_000);
    latest_query_v5.budgets.max_pager_page_acquisitions = Some(100_000);
    let v5_latest = page_v5(&connection, &latest_query_v5, |_| true);
    assert_eq!(ids(&v4_latest), ids(&v5_latest), "latest-revision parity");
    assert!(
        ids(&v5_latest)
            .iter()
            .any(|(_, event_id, revision)| event_id == "alpha-revision" && *revision == 1)
    );
    assert!(
        !ids(&v5_latest)
            .iter()
            .any(|(_, event_id, revision)| event_id == "alpha-revision" && *revision == 0)
    );

    let mut filtered_query_v5 = request(&owners, 10, None);
    filtered_query_v5.worker_filter = Some(Some(WORKER_B));
    filtered_query_v5.turn_id = Some(TURN_A);
    filtered_query_v5.budgets.max_locator_work_units = Some(10_000);
    filtered_query_v5.budgets.max_vm_steps = Some(100_000);
    filtered_query_v5.budgets.max_pager_page_acquisitions = Some(100_000);
    let v5_filtered = page_v5(&connection, &filtered_query_v5, |_| true);
    assert_eq!(
        ids(&v4_filtered),
        ids(&v5_filtered),
        "worker/turn filter parity"
    );

    let mut private_query_v5 = request(&wrong_domain_owner, 10, None);
    private_query_v5.worker_filter = Some(Some(WORKER_B));
    private_query_v5.budgets.max_locator_work_units = Some(10_000);
    private_query_v5.budgets.max_vm_steps = Some(100_000);
    private_query_v5.budgets.max_pager_page_acquisitions = Some(100_000);
    let v5_private = page_v5(&connection, &private_query_v5, |_| true);
    assert!(v4_private.page.observations.is_empty());
    assert!(v5_private.page.observations.is_empty());
    assert_eq!(v4_private.work.block_reads, 0);
    assert_eq!(v5_private.work.block_reads, 0);

    let mut bounded = request(&owners, 10, None);
    bounded.budgets.max_locator_work_units = Some(2);
    bounded.budgets.max_vm_steps = Some(100_000);
    bounded.budgets.max_pager_page_acquisitions = Some(100_000);
    let incomplete = page_v5(&connection, &bounded, |_| true);
    assert!(incomplete.work.locator_work_units <= 2);
    assert!(incomplete.page.has_more);
    assert!(matches!(incomplete.coverage, Coverage::Incomplete { .. }));

    let mut vm_bounded = request(&owners, 10, None);
    vm_bounded.budgets.max_locator_work_units = Some(10_000);
    vm_bounded.budgets.max_vm_steps = Some(1);
    vm_bounded.budgets.max_pager_page_acquisitions = Some(100_000);
    let vm_incomplete = page_v5(&connection, &vm_bounded, |_| true);
    assert!(
        vm_incomplete.work.sqlite_vm_steps > 1,
        "the first completed statement itself crosses the requested VM-step ceiling"
    );
    assert!(vm_incomplete.work.progress_callbacks > 0);
    assert!(matches!(
        vm_incomplete.coverage,
        Coverage::Incomplete { .. }
    ));

    let mut page_bounded = request(&owners, 10, None);
    page_bounded.budgets.max_locator_work_units = Some(10_000);
    page_bounded.budgets.max_vm_steps = Some(100_000);
    page_bounded.budgets.max_pager_page_acquisitions = Some(1);
    let page_incomplete = page_v5(&connection, &page_bounded, |_| true);
    assert!(page_incomplete.work.pager_page_acquisitions >= 1);
    println!(
        "D08_PAGER_BUDGET max=1 measured={} overshoot={} callbacks={} coverage={:?}",
        page_incomplete.work.pager_page_acquisitions,
        page_incomplete.work.pager_page_acquisition_overshoot,
        page_incomplete.work.progress_callbacks,
        page_incomplete.coverage,
    );
    assert_eq!(
        page_incomplete.work.pager_page_acquisition_overshoot,
        page_incomplete
            .work
            .pager_page_acquisitions
            .saturating_sub(1),
        "report measured overshoot rather than claiming a strict callback-time ceiling"
    );
    assert!(matches!(
        page_incomplete.coverage,
        Coverage::Incomplete { .. }
    ));

    let plan = connection
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT locator.event_id, source.source_id
             FROM agenturm_v4_observation_locators AS locator
             JOIN agenturm_v2_source_keys AS source
               ON source.source_key=locator.source_key
             WHERE locator.source_key=1
               AND locator.session_id IS 'session-a'
               AND locator.state IN ('hot', 'archive')
             ORDER BY locator.observed_at_unix_ns DESC,
                      locator.event_id COLLATE BINARY DESC,
                      locator.revision DESC
             LIMIT 1",
        )
        .expect("prepare V5 owner stream plan")
        .query_map([], |row| row.get::<_, String>(3))
        .expect("explain V5 owner stream")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect V5 plan");
    let details = plan.join("\n").to_ascii_uppercase();
    assert!(
        details.contains("AGENTURM_V5_ACTIVE_LOCATORS_BY_OWNER_TIME"),
        "{details}"
    );
    assert!(!details.contains("TEMP B-TREE"), "{details}");
}

#[test]
fn v2_d08_bounded_read() {
    let scratch = Scratch::new();
    let connection = database_at(scratch.path());
    let mut event_ids = Vec::new();
    for index in 0_i64..256 {
        let event_id = format!("archive-event-{index:04}");
        let worker = if index % 64 == 0 { WORKER_B } else { WORKER_A };
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            u64::try_from(index + 1).expect("positive fixture timestamp"),
            Some(worker),
            Some(TURN_A),
            &event_id,
        );
        event_ids.push(event_id);
    }
    for group in event_ids.chunks(128) {
        let archive_input = group
            .iter()
            .map(|event_id| (event_id.as_str(), 0))
            .collect::<Vec<_>>();
        archive(&connection, &archive_input);
    }
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    drop(connection);

    let owners = [owner("harness.alpha", "session-a")];
    let mut outcomes = Vec::new();
    for (name, worker_filter, limit) in [
        ("sparse", Some(Some(WORKER_B)), 16),
        ("continuous", None, 16),
    ] {
        let connection = Connection::open(scratch.path()).expect("open cold D08 workload database");
        connection
            .execute_batch("PRAGMA shrink_memory;")
            .expect("clear D08 pager cache before each workload");
        let mut query = request(&owners, limit, None);
        query.worker_filter = worker_filter;
        query.latest_revision_only = true;
        query.budgets.max_decoded_records = 512;
        query.budgets.max_decoded_bytes = 4 * 1024 * 1024;
        query.budgets.max_block_reads = 8;
        query.budgets.max_candidate_keys = 512;
        query.budgets.max_locator_work_units = Some(10_000);
        query.budgets.max_vm_steps = Some(1_000_000);
        query.budgets.max_pager_page_acquisitions = Some(1_000_000);
        let result = page_v5_at(&connection, &query, 512, |_| true);
        assert!(result.work.sqlite_vm_steps > 0);
        assert!(result.work.pager_page_acquisitions > 0);
        assert_eq!(
            result.work.locator_work_units,
            result.work.locator_visits
                + result.work.latest_revision_probes
                + result.work.revalidation_probes
        );
        assert!(matches!(result.coverage, Coverage::Complete));
        println!(
            "D08_METRIC workload={name} locator_work_units={} locator_visits={} latest_revision_probes={} revalidation_probes={} sqlite_vm_steps={} completed_sql_statements={} progress_callbacks={} pager_page_acquisitions={} pager_cache_misses={} pager_overshoot={} decoded_uncompressed_bytes={} decoded_records={} block_reads={} coverage={:?}",
            result.work.locator_work_units,
            result.work.locator_visits,
            result.work.latest_revision_probes,
            result.work.revalidation_probes,
            result.work.sqlite_vm_steps,
            result.work.completed_sql_statements,
            result.work.progress_callbacks,
            result.work.pager_page_acquisitions,
            result.work.pager_cache_misses,
            result.work.pager_page_acquisition_overshoot,
            result.work.decoded_bytes,
            result.work.decoded_records,
            result.work.block_reads,
            result.coverage,
        );
        outcomes.push((name, result.work));
        drop(connection);
    }
    assert!(outcomes[0].1.locator_work_units > outcomes[1].1.locator_work_units);
    assert!(outcomes[0].1.decoded_bytes > outcomes[1].1.decoded_bytes);
}

#[test]
fn v2_d08_locator_work_counts_every_read_before_execution() {
    let connection = database();
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "archived",
        0,
        1,
        1,
        Some(WORKER_A),
        Some(TURN_A),
        "archived",
    );
    archive(&connection, &[("archived", 0)]);
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let mut query = request(&owners, 10, None);
    query.latest_revision_only = true;
    query.budgets.max_locator_work_units = Some(6);
    query.budgets.max_vm_steps = Some(100_000);
    query.budgets.max_pager_page_acquisitions = Some(100_000);

    let result = page_v5(&connection, &query, |_| true);
    assert_eq!(
        ids(&result),
        vec![("harness.alpha".into(), "archived".into(), 0)]
    );
    assert_eq!(
        result.work.locator_visits, 3,
        "one stream row, one latest-revision row, and one empty stream-exhaustion lookup"
    );
    assert_eq!(result.work.latest_revision_probes, 1);
    assert_eq!(
        result.work.revalidation_probes, 2,
        "charge candidate resolution and archived-scope locator revalidation"
    );
    assert_eq!(result.work.locator_work_units, 6);
    assert!(matches!(result.coverage, Coverage::Complete));
}

#[test]
fn v2_d08_incomplete_page_resumes_without_duplicates_or_omissions() {
    let connection = database();
    for index in 0_i64..10 {
        let event_id = format!("resume-{index:02}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            u64::try_from(index + 1).expect("positive timestamp"),
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let mut bounded = request(&owners, 20, None);
    bounded.budgets.max_locator_work_units = Some(4);
    bounded.budgets.max_vm_steps = Some(100_000);
    bounded.budgets.max_pager_page_acquisitions = Some(100_000);
    let first = page_v5(&connection, &bounded, |_| true);
    assert!(matches!(first.coverage, Coverage::Incomplete { .. }));
    assert!(!first.page.observations.is_empty());
    let cursor = match &first.coverage {
        Coverage::Incomplete {
            before: Some(cursor),
            ..
        } => cursor.clone(),
        coverage => panic!("incomplete page must expose an exclusive resume cursor: {coverage:?}"),
    };

    let mut continuation = request(&owners, 20, Some(&cursor));
    continuation.budgets.max_locator_work_units = Some(100);
    continuation.budgets.max_vm_steps = Some(100_000);
    continuation.budgets.max_pager_page_acquisitions = Some(100_000);
    let second = page_v5(&connection, &continuation, |_| true);
    assert!(matches!(second.coverage, Coverage::Complete));

    let expected = (0_i64..10)
        .map(|index| ("harness.alpha".to_owned(), format!("resume-{index:02}"), 0))
        .collect::<Vec<_>>();
    let combined = ids(&second)
        .into_iter()
        .chain(ids(&first))
        .collect::<Vec<_>>();
    assert_eq!(
        combined, expected,
        "resume has neither duplicates nor omissions"
    );
}

#[test]
fn v2_d08_vm_budget_stops_at_first_crossing_statement_and_resumes() {
    let connection = database();
    const CANDIDATES: i64 = 40;
    const WATERMARK: u64 = CANDIDATES as u64;
    for index in 0_i64..CANDIDATES {
        let event_id = format!("vm-resume-{index:02}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            u64::try_from(index + 1).expect("positive fixture timestamp"),
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let snapshot = ReadSnapshot::new(WATERMARK, None);
    let mut budget = 1_u64;
    let mut previous_completed = 0_u64;
    let mut partial = None;
    for step in 0..128 {
        let mut query = request(&owners, usize::try_from(CANDIDATES).unwrap(), None);
        query.budgets.max_locator_work_units = Some(100_000);
        query.budgets.max_vm_steps = Some(budget);
        query.budgets.max_pager_page_acquisitions = Some(1_000_000);
        let result = page_v5_at(
            &connection,
            &query,
            i64::try_from(WATERMARK).unwrap(),
            |_| true,
        );
        assert!(matches!(
            result.coverage,
            Coverage::Incomplete { snapshot_id, .. } if snapshot_id == snapshot
        ));
        assert!(result.work.sqlite_vm_steps > budget, "step={step}");
        assert!(result.work.completed_sql_statements > previous_completed);
        if previous_completed > 0 {
            assert_eq!(
                result.work.completed_sql_statements,
                previous_completed + 1,
                "budget equals the previous completed-statement total, so exactly the first crossing statement runs (step={step})"
            );
        }
        assert_eq!(
            result.work.locator_work_units,
            result.work.locator_visits
                + result.work.latest_revision_probes
                + result.work.revalidation_probes
        );
        assert!(result.page.has_more);
        if !result.page.observations.is_empty()
            && result.page.observations.len() < usize::try_from(CANDIDATES).unwrap()
        {
            partial = Some(result);
            break;
        }
        assert!(
            result.page.observations.len() < usize::try_from(CANDIDATES).unwrap(),
            "the low budget must stop before the whole candidate set (step={step})"
        );
        previous_completed = result.work.completed_sql_statements;
        budget = result.work.sqlite_vm_steps;
    }
    let first = partial.expect("low VM budget must produce a nonempty partial page");
    let cursor = match &first.coverage {
        Coverage::Incomplete {
            snapshot_id,
            before: Some(cursor),
        } => {
            assert_eq!(*snapshot_id, snapshot);
            assert_eq!(cursor.snapshot_id, snapshot);
            cursor.clone()
        }
        coverage => panic!("partial VM page must expose a resumable cursor: {coverage:?}"),
    };

    let mut continuation = request(&owners, usize::try_from(CANDIDATES).unwrap(), Some(&cursor));
    continuation.budgets.max_locator_work_units = Some(100_000);
    continuation.budgets.max_vm_steps = Some(1_000_000);
    continuation.budgets.max_pager_page_acquisitions = Some(1_000_000);
    let second = page_v5_at(
        &connection,
        &continuation,
        i64::try_from(WATERMARK).unwrap(),
        |_| true,
    );
    assert!(matches!(second.coverage, Coverage::Complete));
    assert_eq!(second.page.snapshot_id, snapshot);
    assert!(!second.page.has_more);
    let expected = (0_i64..CANDIDATES)
        .map(|index| {
            (
                "harness.alpha".to_owned(),
                format!("vm-resume-{index:02}"),
                0,
            )
        })
        .collect::<Vec<_>>();
    let combined = ids(&second)
        .into_iter()
        .chain(ids(&first))
        .collect::<Vec<_>>();
    assert_eq!(
        combined, expected,
        "resuming the VM-bounded page at the same snapshot has no duplicates or omissions"
    );
}

#[test]
fn v2_d08_v5_resume_across_archive_and_watermark_cutoff() {
    let connection = database();
    for index in 1_i64..=12 {
        let event_id = format!("cutoff-{index:02}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index,
            u64::try_from(index).expect("positive fixture timestamp"),
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    archive(
        &connection,
        &[
            ("cutoff-01", 0),
            ("cutoff-02", 0),
            ("cutoff-03", 0),
            ("cutoff-04", 0),
        ],
    );
    archive(
        &connection,
        &[
            ("cutoff-05", 0),
            ("cutoff-06", 0),
            ("cutoff-07", 0),
            ("cutoff-08", 0),
        ],
    );
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let snapshot = ReadSnapshot::new(10, None);
    let expected_ids = |range: std::ops::RangeInclusive<i64>| {
        range
            .map(|index| ("harness.alpha".to_owned(), format!("cutoff-{index:02}"), 0))
            .collect::<Vec<_>>()
    };

    let mut first_query = request(&owners, 20, None);
    first_query.budgets.max_block_reads = 0;
    first_query.budgets.max_locator_work_units = Some(10_000);
    first_query.budgets.max_vm_steps = Some(1_000_000);
    first_query.budgets.max_pager_page_acquisitions = Some(1_000_000);
    let first = page_v5_at(&connection, &first_query, 10, |_| true);
    assert_eq!(ids(&first), expected_ids(9..=10));
    assert!(matches!(
        first.coverage,
        Coverage::Incomplete {
            snapshot_id,
            before: Some(_)
        } if snapshot_id == snapshot
    ));
    assert_eq!(first.page.snapshot_id, snapshot);
    assert_eq!(first.work.block_reads, 0);
    let cursor_one = match &first.coverage {
        Coverage::Incomplete {
            before: Some(cursor),
            ..
        } => cursor.clone(),
        coverage => panic!("hot-to-archive cutoff must expose a cursor: {coverage:?}"),
    };
    assert_eq!(cursor_one.event_id, "cutoff-09");

    let mut second_query = request(&owners, 20, Some(&cursor_one));
    second_query.budgets.max_block_reads = 1;
    second_query.budgets.max_locator_work_units = Some(10_000);
    second_query.budgets.max_vm_steps = Some(1_000_000);
    second_query.budgets.max_pager_page_acquisitions = Some(1_000_000);
    let second = page_v5_at(&connection, &second_query, 10, |_| true);
    assert_eq!(ids(&second), expected_ids(5..=8));
    assert!(matches!(
        second.coverage,
        Coverage::Incomplete {
            snapshot_id,
            before: Some(_)
        } if snapshot_id == snapshot
    ));
    assert_eq!(second.page.snapshot_id, snapshot);
    assert_eq!(second.work.block_reads, 1);
    let cursor_two = match &second.coverage {
        Coverage::Incomplete {
            before: Some(cursor),
            ..
        } => cursor.clone(),
        coverage => panic!("second archive block cutoff must expose a cursor: {coverage:?}"),
    };
    assert_eq!(cursor_two.event_id, "cutoff-05");

    let mut third_query = request(&owners, 20, Some(&cursor_two));
    third_query.budgets.max_block_reads = 8;
    third_query.budgets.max_locator_work_units = Some(10_000);
    third_query.budgets.max_vm_steps = Some(1_000_000);
    third_query.budgets.max_pager_page_acquisitions = Some(1_000_000);
    let third = page_v5_at(&connection, &third_query, 10, |_| true);
    assert_eq!(ids(&third), expected_ids(1..=4));
    assert!(matches!(third.coverage, Coverage::Complete));
    assert_eq!(third.page.snapshot_id, snapshot);
    assert!(!third.page.has_more);

    let combined = ids(&third)
        .into_iter()
        .chain(ids(&second))
        .chain(ids(&first))
        .collect::<Vec<_>>();
    assert_eq!(combined, expected_ids(1..=10));
    assert!(
        !combined
            .iter()
            .any(|(_, event_id, _)| event_id == "cutoff-11" || event_id == "cutoff-12"),
        "records above the snapshot watermark remain outside every resumed page"
    );
}

#[test]
fn v2_d08_pager_interruption_resumes_at_same_snapshot() {
    let connection = database();
    const CANDIDATES: i64 = 64;
    const WATERMARK: u64 = CANDIDATES as u64;
    for index in 0_i64..CANDIDATES {
        let event_id = format!("pager-resume-{index:02}");
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            &event_id,
            0,
            index + 1,
            u64::try_from(index + 1).expect("positive fixture timestamp"),
            Some(WORKER_A),
            Some(TURN_A),
            &event_id,
        );
    }
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let snapshot = ReadSnapshot::new(WATERMARK, None);
    let mut full_query = request(&owners, usize::try_from(CANDIDATES).unwrap(), None);
    full_query.budgets.max_locator_work_units = Some(100_000);
    full_query.budgets.max_vm_steps = Some(10_000_000);
    full_query.budgets.max_pager_page_acquisitions = Some(10_000_000);
    let full = page_v5_at(
        &connection,
        &full_query,
        i64::try_from(WATERMARK).unwrap(),
        |_| true,
    );
    assert!(matches!(full.coverage, Coverage::Complete));
    assert_eq!(
        full.page.observations.len(),
        usize::try_from(CANDIDATES).unwrap()
    );
    let measured = full.work.pager_page_acquisitions;
    assert!(measured > 1);

    let mut partial = None;
    for divisor in [2_u64, 4, 8, 16, 32] {
        let maximum = (measured / divisor).max(1);
        let mut bounded = request(&owners, usize::try_from(CANDIDATES).unwrap(), None);
        bounded.budgets.max_locator_work_units = Some(100_000);
        bounded.budgets.max_vm_steps = Some(10_000_000);
        bounded.budgets.max_pager_page_acquisitions = Some(maximum);
        let result = page_v5_at(
            &connection,
            &bounded,
            i64::try_from(WATERMARK).unwrap(),
            |_| true,
        );
        assert!(result.work.progress_callbacks > 0);
        assert!(result.work.pager_page_acquisitions >= maximum);
        assert_eq!(
            result.work.pager_page_acquisition_overshoot,
            result.work.pager_page_acquisitions.saturating_sub(maximum),
            "record observed overshoot; the sampled pager cutoff is not a runtime hard bound"
        );
        if matches!(result.coverage, Coverage::Incomplete { .. })
            && !result.page.observations.is_empty()
            && result.page.observations.len() < usize::try_from(CANDIDATES).unwrap()
        {
            partial = Some(result);
            break;
        }
    }
    let first = partial.expect("a pager-bounded read must stop at a partial page");
    assert!(first.page.has_more);
    let cursor = match &first.coverage {
        Coverage::Incomplete {
            snapshot_id,
            before: Some(cursor),
        } => {
            assert_eq!(*snapshot_id, snapshot);
            assert_eq!(cursor.snapshot_id, snapshot);
            cursor.clone()
        }
        coverage => panic!("pager-bounded page must expose a resumable cursor: {coverage:?}"),
    };

    let mut continuation = request(&owners, usize::try_from(CANDIDATES).unwrap(), Some(&cursor));
    continuation.budgets.max_locator_work_units = Some(100_000);
    continuation.budgets.max_vm_steps = Some(10_000_000);
    continuation.budgets.max_pager_page_acquisitions = Some(10_000_000);
    let second = page_v5_at(
        &connection,
        &continuation,
        i64::try_from(WATERMARK).unwrap(),
        |_| true,
    );
    assert!(matches!(second.coverage, Coverage::Complete));
    assert_eq!(second.page.snapshot_id, snapshot);
    assert!(!second.page.has_more);
    let expected = (0_i64..CANDIDATES)
        .map(|index| {
            (
                "harness.alpha".to_owned(),
                format!("pager-resume-{index:02}"),
                0,
            )
        })
        .collect::<Vec<_>>();
    let combined = ids(&second)
        .into_iter()
        .chain(ids(&first))
        .collect::<Vec<_>>();
    assert_eq!(
        combined, expected,
        "resuming the pager-bounded page at the same snapshot has no duplicates or omissions"
    );
}

#[test]
fn v2_d08_watermark_between_revisions_selects_visible_revision() {
    let connection = database();
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "revised",
        0,
        10,
        10,
        Some(WORKER_A),
        Some(TURN_A),
        "visible-at-watermark",
    );
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "revised",
        1,
        20,
        20,
        Some(WORKER_A),
        Some(TURN_A),
        "above-watermark",
    );
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");
    let owners = [owner("harness.alpha", "session-a")];
    let mut query = request(&owners, 10, None);
    query.latest_revision_only = true;
    query.budgets.max_locator_work_units = Some(100);
    query.budgets.max_vm_steps = Some(100_000);
    query.budgets.max_pager_page_acquisitions = Some(100_000);

    let result = page_v5_at(&connection, &query, 15, |_| true);
    assert_eq!(
        ids(&result),
        vec![("harness.alpha".into(), "revised".into(), 0)]
    );
    assert!(matches!(result.coverage, Coverage::Complete));
}

#[test]
fn v2_d08_owner_cap_and_nullable_cursor_plans_are_bounded() {
    let connection = database();
    seed(
        &connection,
        1,
        "harness.alpha",
        1,
        "session-a",
        "bounded-owner",
        0,
        1,
        1,
        Some(WORKER_A),
        Some(TURN_A),
        "bounded-owner",
    );
    v5_locator_index::install_fresh_schema(&connection).expect("install V5 stream index");

    let mut owners = vec![owner("harness.alpha", "session-a")];
    owners.extend((0..255).map(|index| owner(&format!("fixture.owner-{index:04}"), "session-a")));
    let mut at_cap = request(&owners, 10, None);
    at_cap.budgets.max_locator_work_units = Some(10_000);
    at_cap.budgets.max_vm_steps = Some(1_000_000);
    at_cap.budgets.max_pager_page_acquisitions = Some(100_000);
    let result = page_v5(&connection, &at_cap, |_| true);
    assert_eq!(
        ids(&result),
        vec![("harness.alpha".into(), "bounded-owner".into(), 0)]
    );
    assert!(matches!(result.coverage, Coverage::Complete));

    owners.push(owner("fixture.owner-over-cap", "session-a"));
    let mut over_cap = request(&owners, 10, None);
    over_cap.budgets.max_locator_work_units = Some(10_000);
    over_cap.budgets.max_vm_steps = Some(1_000_000);
    over_cap.budgets.max_pager_page_acquisitions = Some(100_000);
    let transaction = connection
        .unchecked_transaction()
        .expect("begin over-cap validation read");
    let error = query_v5_in(
        &transaction,
        &over_cap,
        ResolvedCompactSnapshot {
            snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
            history_watermark: SNAPSHOT as i64,
        },
        |_| true,
    )
    .expect_err("257 owners must be rejected before stream materialization");
    assert!(matches!(
        error,
        tiered_history::TieredHistoryError::Invalid("authorized owner count exceeds its bound")
    ));

    for session in [None, Some("session-a")] {
        for with_cursor in [false, true] {
            let cursor_clause = if with_cursor {
                " AND (locator.observed_at_unix_ns, locator.event_id COLLATE BINARY,
                        locator.revision) < (?3, ?4 COLLATE BINARY, ?5)"
            } else {
                ""
            };
            let sql = format!(
                "EXPLAIN QUERY PLAN
                 SELECT locator.event_id, source.source_id
                 FROM agenturm_v4_observation_locators AS locator
                 JOIN agenturm_v2_source_keys AS source
                   ON source.source_key=locator.source_key
                 WHERE locator.source_key=?1
                   AND locator.session_id IS ?2
                   AND locator.state IN ('hot', 'archive')
                   {cursor_clause}
                 ORDER BY locator.observed_at_unix_ns DESC,
                          locator.event_id COLLATE BINARY DESC,
                          locator.revision DESC
                 LIMIT 1"
            );
            let mut bindings = vec![
                Value::Integer(1),
                session.map_or(Value::Null, |value| Value::Text(value.to_owned())),
            ];
            if with_cursor {
                bindings.extend([
                    Value::Integer(100),
                    Value::Text("cursor-event".to_owned()),
                    Value::Integer(0),
                ]);
            }
            let plan = connection
                .prepare(&sql)
                .expect("prepare nullable owner/cursor plan")
                .query_map(params_from_iter(bindings.iter().cloned()), |row| {
                    row.get::<_, String>(3)
                })
                .expect("explain nullable owner/cursor plan")
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("collect nullable owner/cursor plan");
            let details = plan.join("\n").to_ascii_uppercase();
            assert!(
                details.contains("AGENTURM_V5_ACTIVE_LOCATORS_BY_OWNER_TIME"),
                "session={session:?} cursor={with_cursor}: {details}"
            );
            assert!(
                !details.contains("TEMP B-TREE"),
                "session={session:?} cursor={with_cursor}: {details}"
            );
        }
    }
}

#[test]
fn v2_d05_corrupt() {
    let cases = [
        "missing-block",
        "wrong-owner",
        "wrong-ordinal",
        "digest-mismatch",
        "malformed-envelope",
        "bad-frame",
    ];
    for case in cases {
        let connection = database();
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            "corrupt",
            0,
            1,
            20,
            Some(WORKER_A),
            Some(TURN_A),
            "corrupt",
        );
        archive(&connection, &[("corrupt", 0)]);
        let (block_id, ordinal): (i64, i64) = connection
            .query_row(
                "SELECT block_id, record_ordinal FROM agenturm_v4_observation_locators
                 WHERE event_id='corrupt' AND revision=0",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read synthetic archive assignment");
        match case {
            "missing-block" => {
                connection
                    .execute_batch("PRAGMA foreign_keys=OFF;")
                    .expect("disable synthetic fixture foreign keys for corruption");
                connection
                    .execute(
                        "DELETE FROM agenturm_evidence_blocks WHERE block_id=?1",
                        [block_id],
                    )
                    .expect("remove synthetic archive block");
            }
            "wrong-owner" => {
                connection
                    .execute(
                        "UPDATE agenturm_evidence_blocks SET source_id='harness.other'
                         WHERE block_id=?1",
                        [block_id],
                    )
                    .expect("mutate synthetic block owner");
            }
            "wrong-ordinal" => {
                connection
                    .execute(
                        "UPDATE agenturm_v4_observation_locators SET record_ordinal=1
                         WHERE event_id='corrupt' AND revision=0",
                        [],
                    )
                    .expect("mutate synthetic record ordinal");
            }
            "digest-mismatch" => {
                connection
                    .execute(
                        "UPDATE agenturm_v4_observation_locators SET record_digest=zeroblob(32)
                         WHERE event_id='corrupt' AND revision=0",
                        [],
                    )
                    .expect("mutate synthetic record digest");
            }
            "malformed-envelope" => {
                mutate_record(&connection, block_id, ordinal, b"not-an-envelope");
            }
            "bad-frame" => {
                connection
                    .execute(
                        "UPDATE agenturm_evidence_blocks SET frame=zeroblob(length(frame))
                         WHERE block_id=?1",
                        [block_id],
                    )
                    .expect("corrupt synthetic frame");
            }
            _ => unreachable!(),
        }
        let owners = [owner("harness.alpha", "session-a")];
        let query = request(&owners, 4, None);
        assert!(
            page_error(&connection, &query).is_err(),
            "{case} must fail closed instead of returning empty history"
        );
    }
}

fn page_error(
    connection: &Connection,
    query: &TieredHistoryQuery<'_>,
) -> Result<tiered_history::TieredHistoryResult, tiered_history::TieredHistoryError> {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin corrupt read");
    query_in(
        &transaction,
        query,
        ResolvedCompactSnapshot {
            snapshot_id: ReadSnapshot::new(SNAPSHOT, None),
            history_watermark: SNAPSHOT as i64,
        },
        |_| true,
    )
}

fn mutate_record(connection: &Connection, block_id: i64, ordinal: i64, bytes: &[u8]) {
    let transaction = connection.unchecked_transaction().expect("mutate block");
    let block =
        read_evidence_block_by_id_in(&transaction, &owner("harness.alpha", "session-a"), block_id)
            .expect("read block before synthetic record mutation");
    let mut records = block.records;
    records[usize::try_from(ordinal).expect("valid ordinal")] = bytes.to_vec();
    let replacement = prepare_evidence_records(
        &[EvidenceRecord::new(
            owner("harness.alpha", "session-a"),
            20,
            records[0].clone(),
        )],
        1001,
    )
    .expect("prepare malformed record block");
    let archived = insert_prepared_evidence_records_in(&transaction, replacement)
        .expect("insert malformed record block");
    let assignment = archived.assignments[0];
    transaction
        .execute(
            "UPDATE agenturm_v4_observation_locators
             SET block_id=?1,record_ordinal=?2,record_digest=?3
             WHERE event_id='corrupt' AND revision=0",
            params![
                assignment.block_id,
                i64::try_from(assignment.slot).expect("small ordinal"),
                evidence_locator::record_digest_for_envelope(bytes).as_slice(),
            ],
        )
        .expect("point locator at malformed envelope");
    transaction.commit().expect("commit malformed record block");
}

#[test]
fn v2_d05_matches_hot_mixed_and_cold_after_append_correction_and_prune() {
    let make = |mode: &str| {
        let connection = database();
        for (event, time, seq) in [("base-a", 10, 1), ("base-b", 20, 2), ("pruned", 5, 3)] {
            seed(
                &connection,
                1,
                "harness.alpha",
                1,
                "session-a",
                event,
                0,
                seq,
                time,
                Some(WORKER_A),
                Some(TURN_A),
                event,
            );
        }
        match mode {
            "hot" => {}
            "mixed" => archive(&connection, &[("base-a", 0)]),
            "cold" => archive(&connection, &[("base-a", 0), ("base-b", 0)]),
            _ => unreachable!(),
        }
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            "appended",
            0,
            4,
            30,
            Some(WORKER_A),
            Some(TURN_A),
            "appended",
        );
        seed(
            &connection,
            1,
            "harness.alpha",
            1,
            "session-a",
            "base-a",
            1,
            5,
            15,
            Some(WORKER_A),
            Some(TURN_A),
            "corrected",
        );
        if mode == "mixed" {
            archive(&connection, &[("base-b", 0), ("base-a", 1)]);
        } else if mode == "cold" {
            archive(&connection, &[("appended", 0), ("base-a", 1)]);
        }
        connection
            .execute(
                "DELETE FROM agenturm_observations
                 WHERE event_id='pruned' AND revision=0",
                [],
            )
            .expect("prune old hot copy");
        connection
            .execute(
                "UPDATE agenturm_v4_observation_locators
                 SET state='retired',block_id=NULL,record_ordinal=NULL,record_digest=NULL
                 WHERE event_id='pruned' AND revision=0",
                [],
            )
            .expect("retire pruned locator");
        connection
    };
    let owners = [owner("harness.alpha", "session-a")];
    let copies = ["hot", "mixed", "cold"].map(make);
    let results = copies
        .iter()
        .map(|connection| page(connection, &request(&owners, 20, None), |_| true))
        .collect::<Vec<_>>();
    assert_eq!(results[0].page, results[1].page);
    assert_eq!(results[1].page, results[2].page);
    assert_eq!(
        ids(&results[0]),
        vec![
            ("harness.alpha".into(), "base-a".into(), 0),
            ("harness.alpha".into(), "base-a".into(), 1),
            ("harness.alpha".into(), "base-b".into(), 0),
            ("harness.alpha".into(), "appended".into(), 0),
        ]
    );
    let projected_pages = copies
        .iter()
        .map(|connection| {
            page(connection, &request(&owners, 20, None), |row| {
                !matches!(
                    &row.kind,
                    ObservationKind::Activity { category } if category == "base-b"
                )
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(projected_pages[0].page, projected_pages[1].page);
    assert_eq!(projected_pages[1].page, projected_pages[2].page);
    assert!(
        !ids(&projected_pages[0])
            .iter()
            .any(|(_, event_id, _)| event_id == "base-b")
    );

    let mut latest = request(&owners, 20, None);
    latest.latest_revision_only = true;
    let latest_pages = copies
        .iter()
        .map(|connection| page(connection, &latest, |_| true))
        .collect::<Vec<_>>();
    assert_eq!(latest_pages[0].page, latest_pages[1].page);
    assert_eq!(latest_pages[1].page, latest_pages[2].page);
    assert!(
        !ids(&latest_pages[0])
            .iter()
            .any(|(_, event_id, revision)| event_id == "base-a" && *revision == 0),
        "a newer revision in either tier suppresses its older projected revision"
    );
}
