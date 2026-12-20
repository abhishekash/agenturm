//! Direct synthetic coverage for the dormant D04 compaction primitive.
//!
//! These tests intentionally include the owned modules instead of wiring D04
//! into `CompactStore`, ordinary history readers, or admission/replay dispatch.

#![allow(dead_code)]

#[path = "../src/evidence_blocks.rs"]
mod evidence_blocks;
#[path = "../src/evidence_codec.rs"]
mod evidence_codec;
#[path = "../src/evidence_envelope.rs"]
mod evidence_envelope;
#[path = "../src/history_compactor.rs"]
mod history_compactor;

use evidence_blocks::{EvidenceOwner, read_evidence_block_by_id_in};
use evidence_blocks::{
    EvidenceRecord, insert_prepared_evidence_records_in, prepare_evidence_records,
};
use evidence_envelope::EvidenceEnvelopeV4;
use history_compactor::{
    CompactionSnapshot, FaultPoint, HistoryCompactionError, HistoryCompactionGrant,
    MAX_COMPACTION_BATCH_BYTES, MAX_COMPACTION_BATCH_RECORDS, Phase, PinnedRevision,
    compact_one_batch, compact_one_batch_with_hook, test_faults,
};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const SOURCE: &str = "fixture.d04";
const SESSION_A: &str = "session-a";
const SESSION_B: &str = "session-b";
const KIND: &str = "codex.user_text";
const FINGERPRINT: [u8; 32] = [0x35; 32];
const NONCE: [u8; 16] = [0x44; 16];
const INCARNATION: &str = "0123456789abcdef0123456789abcdef";

static UNIQUE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        let path = root.join(format!(
            "agenturm-v2-d04-{tag}-{}-{}",
            std::process::id(),
            UNIQUE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create synthetic test directory");
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("history.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn grant(session_id: &str) -> HistoryCompactionGrant {
    HistoryCompactionGrant {
        source_id: SOURCE.to_owned(),
        session_id: Some(session_id.to_owned()),
        kind: KIND.to_owned(),
        source_fingerprint: FINGERPRINT,
        epoch: 1,
        nonce: NONCE,
    }
}

fn access_domain(grant: &HistoryCompactionGrant) -> String {
    let mut hash = Sha256::new();
    hash.update(b"agenturm-content-approval/1");
    hash.update(grant.source_fingerprint);
    hash.update(grant.epoch.to_be_bytes());
    hash.update(grant.nonce);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn v2_d04_d02_prepare_runs_before_writer_and_keeps_exact_input_assignments() {
    let mut connection = Connection::open_in_memory().expect("open D02 preparation fixture");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install D02 schema");
    let owner_a = EvidenceOwner::new("fixture.a", Some("session-a".into()), "domain-a")
        .expect("valid owner A");
    let owner_b = EvidenceOwner::new("fixture.b", Some("session-b".into()), "domain-b")
        .expect("valid owner B");
    let records = [
        EvidenceRecord::new(owner_b.clone(), 20, b"record-b-0".to_vec()),
        EvidenceRecord::new(owner_a.clone(), 10, b"record-a".to_vec()),
        EvidenceRecord::new(owner_b.clone(), 30, b"record-b-1".to_vec()),
    ];

    let prepared = prepare_evidence_records(&records, 100).expect("prepare outside writer");
    assert!(connection.is_autocommit());
    let blocks_before_insert: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get(0)
        })
        .expect("count blocks before prepared insert");
    assert_eq!(blocks_before_insert, 0, "preparation writes no blocks");

    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("begin writer transaction after preparation");
    let archived = insert_prepared_evidence_records_in(&transaction, prepared)
        .expect("insert already-prepared records");
    assert_eq!(archived.report.archived_records, records.len());
    assert_eq!(archived.assignments.len(), records.len());
    for (input_index, expected) in records.iter().enumerate() {
        let assignment = archived
            .assignments
            .iter()
            .find(|assignment| assignment.input_index == input_index)
            .expect("every prepared input has its exact assignment");
        let block =
            read_evidence_block_by_id_in(&transaction, &expected.owner, assignment.block_id)
                .expect("read exact inserted block");
        assert_eq!(
            block.records.get(assignment.slot),
            Some(&expected.bytes),
            "input {input_index} keeps its exact original block slot"
        );
    }
    transaction.commit().expect("commit prepared archive");
}

fn owner(grant: &HistoryCompactionGrant) -> EvidenceOwner {
    EvidenceOwner::new(
        grant.source_id.clone(),
        grant.session_id.clone(),
        access_domain(grant),
    )
    .expect("valid synthetic evidence owner")
}

fn open_fixture(path: &std::path::Path) -> Connection {
    let connection = Connection::open(path).expect("open synthetic database");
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
                 sequence INTEGER PRIMARY KEY
             );
             CREATE TABLE agenturm_store_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT NOT NULL
             );
             CREATE TABLE agenturm_retention_state (
                 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                 cutoff_unix_ns INTEGER NOT NULL,
                 snapshot_offset INTEGER NOT NULL,
                 minimum_snapshot_id INTEGER NOT NULL
             );
             CREATE TABLE agenturm_content_grants (
                 source_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 source_fingerprint BLOB NOT NULL,
                 epoch INTEGER NOT NULL,
                 nonce BLOB NOT NULL,
                 enabled INTEGER NOT NULL,
                 PRIMARY KEY(source_id, kind)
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
             );
             CREATE TABLE agenturm_v4_observation_locators (
                 source_key INTEGER NOT NULL,
                 session_id TEXT,
                 event_id TEXT NOT NULL COLLATE BINARY,
                 revision INTEGER NOT NULL,
                 history_sequence INTEGER NOT NULL,
                 event_digest BLOB NOT NULL,
                 operation_id TEXT,
                 observed_at_unix_ns INTEGER NOT NULL,
                 worker_id TEXT,
                 turn_id TEXT,
                 state TEXT NOT NULL,
                 block_id INTEGER,
                 record_ordinal INTEGER,
                 record_digest BLOB,
                 PRIMARY KEY(source_key, event_id, revision)
             );",
        )
        .expect("install synthetic compact-v4 fixture schema");
    connection
        .execute_batch(evidence_blocks::SCHEMA_FRAGMENT)
        .expect("install synthetic D02 evidence schema");
    connection
        .execute(
            "INSERT INTO agenturm_v2_source_keys(source_key, source_id) VALUES (1, ?1)",
            [SOURCE.as_bytes()],
        )
        .expect("insert synthetic source key");
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(session_key, source_key, session_id)
             VALUES (1, 1, ?1), (2, 1, ?2)",
            params![SESSION_A.as_bytes(), SESSION_B.as_bytes()],
        )
        .expect("insert synthetic session keys");
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES ('read_incarnation', ?1)",
            [INCARNATION],
        )
        .expect("insert synthetic read incarnation");
    connection
        .execute(
            "INSERT INTO agenturm_retention_state
             (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
             VALUES (1, 0, 0, 0)",
            [],
        )
        .expect("insert synthetic retention barrier");
    connection
        .execute(
            "INSERT INTO agenturm_content_grants
             (source_id, kind, source_fingerprint, epoch, nonce, enabled)
             VALUES (?1, ?2, ?3, 1, ?4, 1)",
            params![SOURCE, KIND, FINGERPRINT.as_slice(), NONCE.as_slice()],
        )
        .expect("insert synthetic content grant");
    connection
}

#[allow(clippy::too_many_arguments)]
fn seed_row(
    connection: &Connection,
    session_id: &str,
    event_id: &str,
    revision: u32,
    sequence: i64,
    observed_at: i64,
    kind_code: i64,
    state_code: Option<i64>,
    kind_json: &str,
) {
    let session_key = if session_id == SESSION_A { 1 } else { 2 };
    let digest: [u8; 32] = Sha256::digest(
        format!("{SOURCE}:{session_id}:{event_id}:{revision}:{sequence}:{kind_json}").as_bytes(),
    )
    .into();
    connection
        .execute(
            "INSERT OR IGNORE INTO agenturm_history_batches(sequence) VALUES (?1)",
            [sequence],
        )
        .expect("insert synthetic history sequence");
    connection
        .execute(
            "INSERT INTO agenturm_observations
             (source_key, event_id, revision, history_sequence, event_digest, scope,
              session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
              kind_json, kind_code, state_code)
             VALUES (1, ?1, ?2, ?3, ?4, 'session', ?5, 'worker-a', 'turn-a',
                     'operation-a', ?6, ?7, ?8, ?9)",
            params![
                event_id,
                i64::from(revision),
                sequence,
                digest.as_slice(),
                session_key,
                observed_at,
                kind_json,
                kind_code,
                state_code,
            ],
        )
        .expect("insert synthetic hot observation");
    connection
        .execute(
            "INSERT INTO agenturm_v4_observation_locators
             (source_key, session_id, event_id, revision, history_sequence,
              event_digest, operation_id, observed_at_unix_ns, worker_id, turn_id,
              state, block_id, record_ordinal, record_digest)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, 'operation-a', ?6, 'worker-a',
                     'turn-a', 'hot', NULL, NULL, NULL)",
            params![
                session_id,
                event_id,
                i64::from(revision),
                sequence,
                digest.as_slice(),
                observed_at,
            ],
        )
        .expect("insert synthetic hot locator");
}

fn seed_activity(connection: &Connection, session_id: &str, event_id: &str, sequence: i64) {
    seed_row(
        connection,
        session_id,
        event_id,
        0,
        sequence,
        10,
        1,
        None,
        r#"{"kind":"activity","category":"fixture"}"#,
    );
}

fn seed_running(connection: &Connection, session_id: &str, event_id: &str, sequence: i64) {
    seed_row(
        connection,
        session_id,
        event_id,
        0,
        sequence,
        10,
        9,
        Some(1),
        r#"{"kind":"lifecycle","state":"running"}"#,
    );
}

fn visible_copy_count(connection: &Connection, event_id: &str, revision: u32) -> i64 {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2)
               + (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2
                    AND state='archive')",
            params![event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .expect("count hot-or-archived exact revision")
}

fn counts(connection: &Connection) -> (i64, i64, i64) {
    connection
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations),
                 (SELECT COUNT(*) FROM agenturm_v4_observation_locators
                  WHERE state='archive'),
                 (SELECT COUNT(*) FROM agenturm_evidence_blocks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("count synthetic hot, archived and block rows")
}

fn assert_archived_payload(
    connection: &Connection,
    grant: &HistoryCompactionGrant,
    event_id: &str,
    revision: u32,
    expected_payload: &str,
) {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin exact archive verification");
    let (block_id, ordinal, stored_digest): (i64, i64, Vec<u8>) = transaction
        .query_row(
            "SELECT block_id, record_ordinal, record_digest
             FROM agenturm_v4_observation_locators
             WHERE source_key=1 AND event_id=?1 COLLATE BINARY AND revision=?2
               AND state='archive'",
            params![event_id, i64::from(revision)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read exact archive locator assignment");
    let block = read_evidence_block_by_id_in(&transaction, &owner(grant), block_id)
        .expect("read exact D02 archive block");
    let encoded = block
        .records
        .get(usize::try_from(ordinal).expect("valid record ordinal"))
        .expect("locator ordinal exists");
    assert_eq!(
        stored_digest.as_slice(),
        Sha256::digest(encoded).as_slice(),
        "locator digest binds the exact encoded envelope bytes"
    );
    let envelope = EvidenceEnvelopeV4::decode(encoded).expect("decode exact v4 envelope");
    assert_eq!(envelope.event_id, event_id);
    assert_eq!(envelope.revision, revision);
    assert_eq!(envelope.payload, expected_payload.as_bytes());
    transaction.commit().expect("finish archive verification");
}

#[test]
fn v2_d04_interrupt_keeps_one_exact_copy_across_reopen_at_every_phase() {
    let points = [
        FaultPoint::AfterSelection,
        FaultPoint::AfterEncoding,
        FaultPoint::AfterBlockInsert,
        FaultPoint::AfterLocatorUpdate,
        FaultPoint::AfterHotDelete,
        FaultPoint::AfterCommit,
    ];
    for point in points {
        let scratch = Scratch::new(&format!("interrupt-{point:?}"));
        let db = scratch.db();
        let connection = open_fixture(&db);
        seed_activity(&connection, SESSION_A, "event-interrupt", 1);
        drop(connection);

        let mut writer = Connection::open(&db).expect("open synthetic writer");
        {
            let _fault = test_faults::install(point);
            assert!(
                matches!(
                    compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[]),
                    Err(HistoryCompactionError::InjectedFailure)
                ),
                "fault point {point:?} must interrupt compaction"
            );
        }
        drop(writer);

        let reopened = Connection::open(&db).expect("reopen after injected interruption");
        assert_eq!(
            visible_copy_count(&reopened, "event-interrupt", 0),
            1,
            "fault point {point:?} leaves exactly one hot-or-archived copy"
        );
        let (hot, archived, blocks) = counts(&reopened);
        if point == FaultPoint::AfterCommit {
            assert_eq!((hot, archived, blocks), (0, 1, 1));
            assert_archived_payload(
                &reopened,
                &grant(SESSION_A),
                "event-interrupt",
                0,
                r#"{"kind":"activity","category":"fixture"}"#,
            );
        } else {
            assert_eq!((hot, archived, blocks), (1, 0, 0));
        }
    }
}

#[test]
fn v2_d04_race_correction_prune_and_owner_change_invalidate_selected_work() {
    // A newer correction inserted after encoding makes the old revision
    // ineligible; no block, locator, or hot-row mutation may escape.
    let correction_scratch = Scratch::new("race-correction");
    let correction_db = correction_scratch.db();
    let mut writer = open_fixture(&correction_db);
    seed_activity(&writer, SESSION_A, "event-race", 1);
    let racer = Connection::open(&correction_db).expect("open synthetic correction connection");
    let mut inserted = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !inserted {
                seed_row(
                    &racer,
                    SESSION_A,
                    "event-race",
                    1,
                    2,
                    20,
                    1,
                    None,
                    r#"{"kind":"activity","category":"correction"}"#,
                );
                inserted = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::StaleCandidate)
    ));
    assert_eq!(counts(&writer), (2, 0, 0));
    assert_eq!(visible_copy_count(&writer, "event-race", 0), 1);
    assert_eq!(visible_copy_count(&writer, "event-race", 1), 1);

    // Retention-barrier advancement expires the selected snapshot before the
    // write transaction; the candidate is discarded without a partial block.
    let prune_scratch = Scratch::new("race-prune");
    let prune_db = prune_scratch.db();
    let mut writer = open_fixture(&prune_db);
    seed_activity(&writer, SESSION_A, "event-prune", 1);
    let racer = Connection::open(&prune_db).expect("open synthetic prune connection");
    let mut pruned = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !pruned {
                racer
                    .execute(
                        "UPDATE agenturm_retention_state
                         SET snapshot_offset=1, minimum_snapshot_id=2
                         WHERE singleton=1",
                        [],
                    )
                    .expect("advance synthetic retention barrier");
                pruned = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::SnapshotExpired)
    ));
    assert_eq!(counts(&writer), (1, 0, 0));

    // A row-level retention prune that retires the exact locator between
    // selection and `BEGIN IMMEDIATE` is also rejected as stale work.
    let pruned_row_scratch = Scratch::new("race-pruned-row");
    let pruned_row_db = pruned_row_scratch.db();
    let mut writer = open_fixture(&pruned_row_db);
    seed_activity(&writer, SESSION_A, "event-pruned-row", 1);
    let racer = Connection::open(&pruned_row_db).expect("open synthetic row-prune connection");
    let mut row_pruned = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !row_pruned {
                racer
                    .execute(
                        "DELETE FROM agenturm_observations
                         WHERE source_key=1 AND event_id='event-pruned-row' AND revision=0",
                        [],
                    )
                    .expect("prune selected synthetic hot row");
                racer
                    .execute(
                        "UPDATE agenturm_v4_observation_locators SET state='retired'
                         WHERE source_key=1 AND event_id='event-pruned-row' AND revision=0",
                        [],
                    )
                    .expect("retire pruned synthetic locator");
                row_pruned = true;
            }
        });
    assert!(matches!(
        result,
        Err(HistoryCompactionError::StaleCandidate)
    ));
    assert_eq!(counts(&writer), (0, 0, 0));

    // Revoking or changing the exact owner marker after selection also fences
    // the transaction before any D02 rows are inserted.
    let grant_scratch = Scratch::new("race-grant");
    let grant_db = grant_scratch.db();
    let mut writer = open_fixture(&grant_db);
    seed_activity(&writer, SESSION_A, "event-grant-race", 1);
    let racer = Connection::open(&grant_db).expect("open synthetic grant connection");
    let mut changed = false;
    let result =
        compact_one_batch_with_hook(&mut writer, &grant(SESSION_A), 100, None, &[], |phase| {
            if phase == Phase::Encoding && !changed {
                racer
                    .execute(
                        "UPDATE agenturm_content_grants SET enabled=0
                         WHERE source_id=?1 AND kind=?2",
                        params![SOURCE, KIND],
                    )
                    .expect("revoke synthetic grant");
                changed = true;
            }
        });
    assert!(matches!(result, Err(HistoryCompactionError::GrantChanged)));
    assert_eq!(counts(&writer), (1, 0, 0));
}

#[test]
fn v2_d04_yield_admission_commits_between_bounded_batches() {
    let scratch = Scratch::new("yield");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    for index in 0..(MAX_COMPACTION_BATCH_RECORDS + 2) {
        seed_activity(
            &writer,
            SESSION_A,
            &format!("old-{index:03}"),
            i64::try_from(index + 1).expect("small sequence"),
        );
    }

    let first = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact first bounded batch");
    assert_eq!(first.selected_records, MAX_COMPACTION_BATCH_RECORDS);
    assert_eq!(first.archived_records, MAX_COMPACTION_BATCH_RECORDS);
    assert!(first.committed);
    assert_eq!(counts(&writer), (2, MAX_COMPACTION_BATCH_RECORDS as i64, 1));

    // A second admission connection commits while no compaction transaction is
    // open. The next batch sees both remaining cold rows and the new row.
    let admitter = Connection::open(&db).expect("open synthetic admission connection");
    seed_activity(&admitter, SESSION_A, "pending-admission", 200);
    let second = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("compact after admission yielded between batches");
    assert_eq!(second.selected_records, 3);
    assert_eq!(second.archived_records, 3);
    assert!(second.committed);
    assert_eq!(
        counts(&writer),
        (0, MAX_COMPACTION_BATCH_RECORDS as i64 + 3, 2)
    );
    assert_eq!(visible_copy_count(&writer, "pending-admission", 0), 1);
}

#[test]
fn v2_d04_protected_pins_inflight_recent_grants_and_snapshot_are_not_moved() {
    let scratch = Scratch::new("protected");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    seed_activity(&writer, SESSION_A, "eligible", 1);
    seed_activity(&writer, SESSION_A, "pinned", 2);
    seed_activity(&writer, SESSION_A, "recent", 3);
    writer
        .execute(
            "UPDATE agenturm_observations SET observed_at_unix_ns=1000
             WHERE event_id='recent'",
            [],
        )
        .expect("mark one synthetic event recent");
    writer
        .execute(
            "UPDATE agenturm_v4_observation_locators SET observed_at_unix_ns=1000
             WHERE event_id='recent'",
            [],
        )
        .expect("keep the recent locator exact");
    seed_running(&writer, SESSION_B, "running-work", 4);

    let pinned = [PinnedRevision {
        event_id: "pinned".to_owned(),
        revision: 0,
    }];
    let result = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &pinned)
        .expect("compact only unprotected cold records");
    assert_eq!(result.selected_records, 1);
    assert_eq!(result.archived_records, 1);
    assert_eq!(visible_copy_count(&writer, "eligible", 0), 1);
    assert_eq!(visible_copy_count(&writer, "pinned", 0), 1);
    assert_eq!(visible_copy_count(&writer, "recent", 0), 1);
    assert_eq!(visible_copy_count(&writer, "running-work", 0), 1);

    let running = compact_one_batch(&mut writer, &grant(SESSION_B), 100, None, &[])
        .expect("running work is protected");
    assert_eq!(running.selected_records, 0);
    assert_eq!(running.archived_records, 0);
    assert_eq!(visible_copy_count(&writer, "running-work", 0), 1);

    let wrong_snapshot = CompactionSnapshot {
        snapshot_id: 1,
        incarnation: "ffffffffffffffffffffffffffffffff".to_owned(),
    };
    assert!(matches!(
        compact_one_batch(
            &mut writer,
            &grant(SESSION_A),
            100,
            Some(&wrong_snapshot),
            &[],
        ),
        Err(HistoryCompactionError::SnapshotExpired)
    ));

    let mut wrong_grant = grant(SESSION_A);
    wrong_grant.nonce[0] ^= 0xff;
    assert!(matches!(
        compact_one_batch(&mut writer, &wrong_grant, 100, None, &[]),
        Err(HistoryCompactionError::GrantChanged)
    ));
}

#[test]
fn v2_d04_batch_is_bounded_by_aggregate_envelope_bytes() {
    let scratch = Scratch::new("byte-bound");
    let db = scratch.db();
    let mut writer = open_fixture(&db);
    let large_payload = format!(
        r#"{{"kind":"activity","category":"{}"}}"#,
        "x".repeat(180_000)
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-a",
        0,
        1,
        10,
        1,
        None,
        &large_payload,
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-b",
        0,
        2,
        10,
        1,
        None,
        &large_payload,
    );
    seed_row(
        &writer,
        SESSION_A,
        "large-c",
        0,
        3,
        10,
        1,
        None,
        &large_payload,
    );
    let outcome = compact_one_batch(&mut writer, &grant(SESSION_A), 100, None, &[])
        .expect("run aggregate-byte-bounded compaction");
    assert_eq!(outcome.selected_records, 2);
    assert_eq!(outcome.archived_records, 2);
    assert!(outcome.archived_records <= MAX_COMPACTION_BATCH_RECORDS);
    assert!(MAX_COMPACTION_BATCH_BYTES < i64::MAX as usize);
    assert_eq!(counts(&writer), (1, 2, 2));
}
