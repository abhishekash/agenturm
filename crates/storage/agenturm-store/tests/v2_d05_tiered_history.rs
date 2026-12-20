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

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPosition,
    ReadSnapshot,
};
use evidence_blocks::{
    EvidenceOwner, EvidenceRecord, insert_prepared_evidence_records_in, prepare_evidence_records,
    read_evidence_block_by_id_in,
};
use evidence_envelope::EvidenceEnvelopeV4;
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tiered_history::{
    Coverage, ReadBudgets, ResolvedCompactSnapshot, TieredHistoryQuery, query_in,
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
