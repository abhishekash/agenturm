//! Synthetic contract tests for the isolated compact-v3 replay index.
//!
//! These tests exercise the module against its local schema fragment. They do
//! not imply that CompactStore admission, retention, projection, or capability
//! hooks are integrated; those remain orchestrator-owned.

#[path = "../src/replay_index.rs"]
mod replay_index;

use replay_index::{
    ReplayIndexError, RetiredEvent, SCHEMA_FRAGMENT, has_newer_retired_revision_in,
    latest_retired_revision_in, prior_event_digest_in, record_retired_event_in,
    record_retired_events_in, validate_schema, validate_source_integrity_in,
};
use rusqlite::{Connection, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const SOURCE: &str = "fixture.source";

fn digest(seed: &str) -> [u8; 32] {
    Sha256::digest(seed.as_bytes()).into()
}

fn database() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic database");
    connection
        .execute_batch(SCHEMA_FRAGMENT)
        .expect("install isolated replay schema");
    validate_schema(&connection).expect("validate isolated replay schema");
    connection
}

#[test]
fn v2_d06_schema_fragment_owns_three_tables_and_no_named_indexes() {
    let connection = database();
    let objects = connection
        .prepare(
            "SELECT type, name FROM sqlite_schema
             WHERE name NOT LIKE 'sqlite_%'
             ORDER BY type, name",
        )
        .expect("prepare D06 schema inventory")
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("query D06 schema inventory")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read D06 schema inventory");
    assert_eq!(
        objects,
        [
            ("table".to_owned(), "agenturm_v3_replay_blocks".to_owned()),
            ("table".to_owned(), "agenturm_v3_replay_manifest".to_owned()),
            ("table".to_owned(), "agenturm_v3_replay_overflow".to_owned()),
        ]
    );
}

fn write_retired(
    connection: &mut Connection,
    source: &str,
    event: &str,
    revision: u32,
    event_digest: [u8; 32],
) -> Result<(), ReplayIndexError> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin writer transaction");
    record_retired_event_in(&transaction, source, event, revision, event_digest)?;
    transaction.commit().expect("commit writer transaction");
    Ok(())
}

fn create_receipt_fixture(connection: &Connection) {
    connection
        .execute_batch(
            "CREATE TABLE agenturm_ingest_receipts (
                 request_id TEXT PRIMARY KEY NOT NULL,
                 source_id TEXT NOT NULL,
                 batch_digest BLOB NOT NULL,
                 event_count INTEGER NOT NULL
             );
             CREATE TABLE agenturm_history_batches (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 request_id TEXT NOT NULL UNIQUE,
                 admitted_at_unix_ns INTEGER NOT NULL
             );
             CREATE TABLE fixture_source_state (
                 source_id TEXT PRIMARY KEY NOT NULL,
                 cursor TEXT NOT NULL
             );",
        )
        .expect("create synthetic authoritative receipt controls");
}

fn seed_receipt(connection: &Connection, request_id: &str, request_digest: [u8; 32]) {
    connection
        .execute(
            "INSERT INTO agenturm_ingest_receipts
                 (request_id, source_id, batch_digest, event_count)
             VALUES (?1, ?2, ?3, 1)",
            params![request_id, SOURCE, request_digest.as_slice()],
        )
        .expect("seed exact request receipt");
    connection
        .execute(
            "INSERT INTO agenturm_history_batches (sequence, request_id, admitted_at_unix_ns)
             VALUES (73, ?1, 123)",
            [request_id],
        )
        .expect("seed exact history-batch identity");
}

fn assert_receipt_unchanged(connection: &Connection, request_id: &str, expected: [u8; 32]) {
    let (source, stored_digest, event_count): (String, Vec<u8>, i64) = connection
        .query_row(
            "SELECT source_id, batch_digest, event_count
             FROM agenturm_ingest_receipts WHERE request_id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read authoritative receipt");
    assert_eq!(source, SOURCE);
    assert_eq!(stored_digest, expected);
    assert_eq!(event_count, 1);
    assert_eq!(
        connection
            .query_row(
                "SELECT sequence FROM agenturm_history_batches WHERE request_id = ?1",
                [request_id],
                |row| row.get::<_, i64>(0),
            )
            .expect("read authoritative history identity"),
        73
    );
}

#[test]
fn v2_d06_exact_old_identical_replay_is_zero_write_and_receipts_remain_authoritative() {
    let mut connection = database();
    create_receipt_fixture(&connection);
    let request_digest = digest("request-batch");
    seed_receipt(&connection, "request-original", request_digest);
    let event_digest = digest("retired-event");
    write_retired(&mut connection, SOURCE, "event-older", 2, event_digest)
        .expect("write retired event");

    let before_replay = connection.total_changes();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin replay transaction");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-older", 2)
            .expect("read exact old digest"),
        Some(event_digest)
    );
    record_retired_event_in(&transaction, SOURCE, "event-older", 2, event_digest)
        .expect("exact replay must be accepted");
    assert_eq!(
        transaction
            .query_row(
                "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
                 WHERE source_id = ?1",
                [SOURCE],
                |row| row.get::<_, i64>(0),
            )
            .expect("read manifest after exact replay"),
        1,
        "an exact replay must not increment the retired revision count"
    );
    validate_source_integrity_in(&transaction, SOURCE)
        .expect("exact replay must leave source integrity valid");
    assert_eq!(
        transaction.total_changes(),
        before_replay,
        "identical replay must not write a row or rewrite a block"
    );
    transaction.commit().expect("commit zero-write replay");

    assert_receipt_unchanged(&connection, "request-original", request_digest);
}

#[test]
fn v2_d06_conflict_changed_old_payload_is_rejected_by_all_digest_bytes() {
    let mut connection = database();
    let original = digest("old-payload");
    write_retired(&mut connection, SOURCE, "event-conflict", 4, original)
        .expect("write original retired event");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin conflicting replay");
    let changed = digest("changed-old-payload");
    assert!(matches!(
        record_retired_event_in(&transaction, SOURCE, "event-conflict", 4, changed),
        Err(ReplayIndexError::EventConflict { event_id }) if event_id == "event-conflict"
    ));
    drop(transaction);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin exact read");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-conflict", 4)
            .expect("read retained digest"),
        Some(original)
    );
    transaction.commit().expect("close read transaction");
}

#[test]
fn v2_d06_older_retired_correction_blocks_restoring_old_content() {
    let mut connection = database();
    let original = digest("revision-zero");
    let correction = digest("revision-two");
    write_retired(&mut connection, SOURCE, "event-corrected", 0, original)
        .expect("write original revision");
    write_retired(&mut connection, SOURCE, "event-corrected", 2, correction)
        .expect("write correcting revision");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin correction checks");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-corrected", 0)
            .expect("read exact old revision"),
        Some(original)
    );
    assert_eq!(
        latest_retired_revision_in(&transaction, SOURCE, "event-corrected")
            .expect("read highest retired revision"),
        Some(2)
    );
    assert!(
        has_newer_retired_revision_in(&transaction, SOURCE, "event-corrected", 0)
            .expect("check newer correction")
    );
    assert!(
        !has_newer_retired_revision_in(&transaction, SOURCE, "event-corrected", 2)
            .expect("check current correction")
    );
    assert!(matches!(
        record_retired_event_in(
            &transaction,
            SOURCE,
            "event-corrected",
            0,
            digest("restored-but-changed")
        ),
        Err(ReplayIndexError::EventConflict { .. })
    ));
    transaction.commit().expect("close correction checks");
}

#[test]
fn v2_d06_late_below_cutoff_event_advances_only_a_valid_committed_checkpoint() {
    let mut connection = database();
    create_receipt_fixture(&connection);
    let valid_request_digest = digest("valid-late-request");
    seed_receipt(&connection, "late-request", valid_request_digest);
    connection
        .execute(
            "INSERT INTO fixture_source_state (source_id, cursor) VALUES (?1, 'cursor-before')",
            [SOURCE],
        )
        .expect("seed source checkpoint");
    connection
        .execute_batch(
            "CREATE TABLE fixture_retention (
                 singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                 cutoff_unix_ns INTEGER NOT NULL
             );
             INSERT INTO fixture_retention VALUES (1, 100);",
        )
        .expect("seed retention cutoff");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin valid late-event transaction");
    let (stored_source, stored_request_digest): (String, Vec<u8>) = transaction
        .query_row(
            "SELECT source_id, batch_digest FROM agenturm_ingest_receipts
             WHERE request_id = 'late-request'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read exact request identity");
    assert_eq!(stored_source, SOURCE);
    assert_eq!(stored_request_digest, valid_request_digest);
    let observed_at = 50;
    let cutoff: i64 = transaction
        .query_row(
            "SELECT cutoff_unix_ns FROM fixture_retention WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .expect("read cutoff");
    assert!(observed_at < cutoff);
    record_retired_event_in(
        &transaction,
        SOURCE,
        "late-event",
        0,
        digest("late-event-payload"),
    )
    .expect("record exact late event");
    transaction
        .execute(
            "UPDATE fixture_source_state SET cursor = 'cursor-after'
             WHERE source_id = ?1 AND cursor = 'cursor-before'",
            [SOURCE],
        )
        .expect("advance valid source checkpoint");
    transaction
        .commit()
        .expect("commit late event and checkpoint");

    assert_eq!(
        connection
            .query_row(
                "SELECT cursor FROM fixture_source_state WHERE source_id = ?1",
                [SOURCE],
                |row| row.get::<_, String>(0),
            )
            .expect("read committed checkpoint"),
        "cursor-after"
    );

    // Reusing a receipt ID with a changed request digest is invalid and must
    // not advance the checkpoint. The receipt/history identity stays exact.
    let invalid = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin invalid late retry");
    let changed_request_digest = digest("different-late-request");
    let receipt_matches: bool = invalid
        .query_row(
            "SELECT EXISTS(
             SELECT 1 FROM agenturm_ingest_receipts
             WHERE request_id = 'late-request' AND source_id = ?1 AND batch_digest = ?2
         )",
            params![SOURCE, changed_request_digest.as_slice()],
            |row| row.get(0),
        )
        .expect("check exact request receipt");
    assert!(!receipt_matches);
    drop(invalid);
    assert_eq!(
        connection
            .query_row(
                "SELECT cursor FROM fixture_source_state WHERE source_id = ?1",
                [SOURCE],
                |row| row.get::<_, String>(0),
            )
            .expect("read checkpoint after invalid retry"),
        "cursor-after"
    );
    assert_receipt_unchanged(&connection, "late-request", valid_request_digest);
}

#[test]
fn v2_d06_crash_rolls_back_replay_index_and_checkpoint_together() {
    let mut connection = database();
    create_receipt_fixture(&connection);
    let request_digest = digest("crash-request");
    seed_receipt(&connection, "crash-request", request_digest);
    connection
        .execute(
            "INSERT INTO fixture_source_state (source_id, cursor) VALUES (?1, 'before-crash')",
            [SOURCE],
        )
        .expect("seed source checkpoint");
    let event_digest = digest("crash-event");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin transaction that will be interrupted");
    record_retired_event_in(&transaction, SOURCE, "crash-event", 1, event_digest)
        .expect("write replay index before injected crash");
    transaction
        .execute(
            "UPDATE fixture_source_state SET cursor = 'must-rollback' WHERE source_id = ?1",
            [SOURCE],
        )
        .expect("write checkpoint before injected crash");
    transaction.rollback().expect("rollback injected crash");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin post-crash checks");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "crash-event", 1)
            .expect("read post-crash event digest"),
        None
    );
    assert!(
        !transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agenturm_v3_replay_manifest
                 WHERE source_id = ?1)",
                [SOURCE],
                |row| row.get::<_, bool>(0),
            )
            .expect("check rolled-back manifest"),
        "the manifest insert must roll back with the replay row"
    );
    validate_source_integrity_in(&transaction, SOURCE)
        .expect("empty rolled-back source has no manifest or retired rows");
    assert_eq!(
        transaction
            .query_row(
                "SELECT cursor FROM fixture_source_state WHERE source_id = ?1",
                [SOURCE],
                |row| row.get::<_, String>(0),
            )
            .expect("read post-crash checkpoint"),
        "before-crash"
    );
    transaction.commit().expect("close post-crash checks");
    assert_receipt_unchanged(&connection, "crash-request", request_digest);
}

#[test]
fn v2_d06_oversized_revision_group_uses_bounded_exact_overflow() {
    let mut connection = database();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin oversized event fixture");
    record_retired_events_in(
        &transaction,
        &[
            RetiredEvent {
                source_id: SOURCE.to_owned(),
                event_id: "event/a".to_owned(),
                revision: 0,
                event_digest: digest("event-a"),
            },
            RetiredEvent {
                source_id: SOURCE.to_owned(),
                event_id: "event/z".to_owned(),
                revision: 0,
                event_digest: digest("event-z"),
            },
        ],
    )
    .expect("seed frame surrounding the overflow identity");
    for revision in 0..=replay_index::MAX_BLOCK_RECORDS as u32 {
        record_retired_event_in(
            &transaction,
            SOURCE,
            "event/m",
            revision,
            digest(&format!("revision-{revision}")),
        )
        .expect("record full exact revision");
    }
    let overflow_count: i64 = transaction
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v3_replay_overflow
             WHERE source_id = ?1 AND event_id = 'event/m'",
            [SOURCE],
            |row| row.get(0),
        )
        .expect("count overflow rows");
    assert_eq!(overflow_count, (replay_index::MAX_BLOCK_RECORDS + 1) as i64);
    assert_eq!(
        latest_retired_revision_in(&transaction, SOURCE, "event/m")
            .expect("read exact overflow head"),
        Some(replay_index::MAX_BLOCK_RECORDS as u32)
    );
    validate_source_integrity_in(&transaction, SOURCE)
        .expect("overflow identity inside a locator gap remains tier-disjoint");
    transaction
        .commit()
        .expect("commit oversized event fixture");
}

#[test]
fn v2_d06_split_frames_keep_exact_locators_across_boundaries() {
    let mut connection = database();
    let records = (0..300)
        .map(|index| RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: format!("event/{index:04}"),
            revision: 0,
            event_digest: digest(&format!("split-event-{index}")),
        })
        .collect::<Vec<_>>();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin split-frame fixture");
    record_retired_events_in(&transaction, &records).expect("pack records into exact frames");
    assert_eq!(
        transaction
            .query_row(
                "SELECT COUNT(*) FROM agenturm_v3_replay_blocks",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count bounded frames"),
        2
    );
    for (index, record) in records.iter().enumerate() {
        assert_eq!(
            prior_event_digest_in(
                &transaction,
                &record.source_id,
                &record.event_id,
                record.revision
            )
            .expect("read exact record across frame boundary"),
            Some(record.event_digest),
            "record {index} lost its exact digest"
        );
    }
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event/0150-a", 0)
            .expect("check exact gap lookup"),
        None,
        "a locator range must not act as probabilistic membership"
    );
    assert_eq!(
        transaction
            .query_row(
                "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
                 WHERE source_id = ?1",
                [SOURCE],
                |row| row.get::<_, i64>(0),
            )
            .expect("read batch-written manifest count"),
        records.len() as i64
    );
    validate_source_integrity_in(&transaction, SOURCE)
        .expect("fresh batch source integrity must validate");
    transaction.commit().expect("commit split-frame fixture");
}

#[test]
fn v2_d06_overlapping_schema_valid_block_ranges_fail_closed() {
    let mut connection = database();
    let records = (0..300)
        .map(|index| RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: format!("event/{index:04}"),
            revision: 0,
            event_digest: digest(&format!("overlap-event-{index}")),
        })
        .collect::<Vec<_>>();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin overlapping-range fixture");
    record_retired_events_in(&transaction, &records).expect("seed disjoint replay blocks");
    transaction.commit().expect("commit disjoint replay blocks");

    // Keep the table definition and every row-level CHECK valid, but move the
    // second locator into the first block's range. The frame mismatch is not
    // needed to detect the overlap: the indexed candidate's neighbor is enough.
    let changed = connection
        .execute(
            "UPDATE agenturm_v3_replay_blocks
             SET first_event_id = 'event/0100'
             WHERE source_id = ?1 AND last_event_id = 'event/0299'",
            [SOURCE],
        )
        .expect("corrupt only the second block locator");
    assert_eq!(changed, 1);
    validate_schema(&connection).expect("schema remains exact after row corruption");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin overlapping-range lookup");
    assert!(matches!(
        prior_event_digest_in(&transaction, SOURCE, "event/0100", 0),
        Err(ReplayIndexError::CorruptState(
            "replay block locator ranges overlap"
        ))
    ));
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay block locator ranges overlap"
        ))
    ));
    transaction
        .commit()
        .expect("close overlapping-range lookup");
}

#[test]
fn v2_d06_event_split_between_overflow_and_block_fails_closed() {
    let mut connection = database();
    let block_digest = digest("block-tier-revision");
    write_retired(&mut connection, SOURCE, "event-split-tier", 3, block_digest)
        .expect("seed block-tier revision");
    connection
        .execute(
            "INSERT INTO agenturm_v3_replay_overflow
                 (source_id, event_id, revision, event_digest)
             VALUES (?1, 'event-split-tier', 4, ?2)",
            params![SOURCE, digest("overflow-tier-revision").as_slice()],
        )
        .expect("seed schema-valid duplicate event in overflow");
    validate_schema(&connection).expect("schema remains exact after tier corruption");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin split-tier lookups");
    assert!(matches!(
        prior_event_digest_in(&transaction, SOURCE, "event-split-tier", 3),
        Err(ReplayIndexError::CorruptState(
            "event revisions are split between replay storage tiers"
        ))
    ));
    assert!(matches!(
        latest_retired_revision_in(&transaction, SOURCE, "event-split-tier"),
        Err(ReplayIndexError::CorruptState(
            "event revisions are split between replay storage tiers"
        ))
    ));
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "event revisions are split between replay storage tiers"
        ))
    ));
    transaction.commit().expect("close split-tier lookups");
}

#[test]
fn v2_d06_batch_append_uses_exact_existing_overflow_rows() {
    let mut connection = database();
    for revision in 0..=replay_index::MAX_BLOCK_RECORDS as u32 {
        write_retired(
            &mut connection,
            SOURCE,
            "event-overflow-batch",
            revision,
            digest(&format!("overflow-batch-{revision}")),
        )
        .expect("seed overflow-only replay state");
    }

    let existing_digest = digest("overflow-batch-0");
    let new_digest = digest("after-overflow-batch");
    let records = [
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-overflow-batch".to_owned(),
            revision: 0,
            event_digest: existing_digest,
        },
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-after-overflow".to_owned(),
            revision: 0,
            event_digest: new_digest,
        },
    ];
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin batch append against overflow-only index");
    record_retired_events_in(&transaction, &records)
        .expect("bounded existence probe must select the existing-index path");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-overflow-batch", 0)
            .expect("read exact overflow replay"),
        Some(existing_digest)
    );
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-after-overflow", 0)
            .expect("read batch append"),
        Some(new_digest)
    );
    transaction.commit().expect("commit batch append");
}

#[test]
fn v2_d06_batch_tail_append_preflights_conflicts_and_counts_only_new_revisions() {
    let mut connection = database();
    let first_digest = digest("batch-first");
    let second_digest = digest("batch-second");
    write_retired(&mut connection, SOURCE, "event-a", 0, first_digest)
        .expect("seed existing tail event");

    let records = [
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-a".to_owned(),
            revision: 0,
            event_digest: first_digest,
        },
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-b".to_owned(),
            revision: 0,
            event_digest: second_digest,
        },
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-c".to_owned(),
            revision: 0,
            event_digest: digest("batch-third"),
        },
    ];
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin tail batch");
    record_retired_events_in(&transaction, &records).expect("append exact batch");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-b", 0).expect("read appended event"),
        Some(second_digest)
    );
    let manifest_count: i64 = transaction
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
             WHERE source_id = ?1",
            [SOURCE],
            |row| row.get(0),
        )
        .expect("read exact manifest count");
    assert_eq!(
        manifest_count, 3,
        "identical replay must not increment count"
    );

    let conflicting = [
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-0".to_owned(),
            revision: 0,
            event_digest: digest("valid-earlier-sorted-candidate"),
        },
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-b".to_owned(),
            revision: 0,
            event_digest: digest("changed-batch-second"),
        },
        RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: "event-z".to_owned(),
            revision: 0,
            event_digest: digest("must-not-be-written"),
        },
    ];
    assert!(matches!(
        record_retired_events_in(&transaction, &conflicting),
        Err(ReplayIndexError::EventConflict { .. })
    ));
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-0", 0)
            .expect("check conflict preflight did not append"),
        None
    );
    let unchanged_manifest_count: i64 = transaction
        .query_row(
            "SELECT retired_revision_count FROM agenturm_v3_replay_manifest
             WHERE source_id = ?1",
            [SOURCE],
            |row| row.get(0),
        )
        .expect("re-read exact manifest count");
    assert_eq!(unchanged_manifest_count, manifest_count);
    transaction.commit().expect("commit verified tail batch");
}

#[test]
fn v2_d06_oversized_batch_is_rejected_before_any_write() {
    let mut connection = database();
    let records = (0..=2048)
        .map(|index| RetiredEvent {
            source_id: SOURCE.to_owned(),
            event_id: format!("event-batch-{index:04}"),
            revision: 0,
            event_digest: digest(&format!("batch-{index}")),
        })
        .collect::<Vec<_>>();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin oversized batch");
    assert!(matches!(
        record_retired_events_in(&transaction, &records),
        Err(ReplayIndexError::InvalidInput(
            "retired-event batch exceeds its bound"
        ))
    ));
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, &records[0].event_id, 0)
            .expect("check oversized batch write"),
        None
    );
    let manifest_count: i64 = transaction
        .query_row(
            "SELECT count(*) FROM agenturm_v3_replay_manifest WHERE source_id = ?1",
            [SOURCE],
            |row| row.get(0),
        )
        .expect("check oversized batch manifest");
    assert_eq!(manifest_count, 0);
    transaction.commit().expect("commit oversized no-op check");
}

#[test]
fn v2_d06_integrity_tampered_compressed_frame_fails_closed() {
    let mut connection = database();
    write_retired(
        &mut connection,
        SOURCE,
        "event-integrity",
        0,
        digest("integrity-payload"),
    )
    .expect("write integrity fixture");
    connection
        .execute(
            "UPDATE agenturm_v3_replay_blocks
             SET frame = zeroblob(length(frame)) WHERE source_id = ?1",
            [SOURCE],
        )
        .expect("tamper compressed frame");
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin integrity read");
    assert!(matches!(
        prior_event_digest_in(&transaction, SOURCE, "event-integrity", 0),
        Err(ReplayIndexError::CorruptState(_))
    ));
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(_))
    ));
    transaction.commit().expect("close integrity read");
}

#[test]
fn v2_d06_integrity_checksum_valid_malformed_frame_fails_closed() {
    let mut connection = database();
    write_retired(
        &mut connection,
        SOURCE,
        "event-malformed-frame",
        0,
        digest("malformed-frame-payload"),
    )
    .expect("write malformed-frame fixture");

    // ARIX v1, one group, then an impossible one-byte shared prefix with no
    // previous event. Keep the compressed bytes and their checksum consistent
    // so the bounded decoder reaches and rejects the malformed frame parser data.
    let mut raw = b"ARIX\x01\x01\x00\x01\x00\x01\x00x\x01\x00".to_vec();
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&digest("malformed-frame-digest"));
    let frame = zstd::stream::encode_all(std::io::Cursor::new(&raw), 3)
        .expect("compress malformed but bounded frame");
    let frame_digest: [u8; 32] = Sha256::digest(&frame).into();
    connection
        .execute(
            "UPDATE agenturm_v3_replay_blocks
             SET raw_length = ?2, frame_digest = ?3, frame = ?4
             WHERE source_id = ?1 AND last_event_id = 'event-malformed-frame'",
            params![SOURCE, raw.len() as i64, frame_digest.as_slice(), frame],
        )
        .expect("store malformed frame with matching checksum");
    let (stored_frame, stored_digest): (Vec<u8>, Vec<u8>) = connection
        .query_row(
            "SELECT frame, frame_digest FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id = 'event-malformed-frame'",
            [SOURCE],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read malformed frame and matching checksum");
    let actual_digest: [u8; 32] = Sha256::digest(stored_frame).into();
    assert_eq!(
        stored_digest, actual_digest,
        "the parser rejection must happen after the stored checksum passes"
    );

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin checksum-valid malformed-frame read");
    assert!(matches!(
        prior_event_digest_in(&transaction, SOURCE, "event-malformed-frame", 0),
        Err(ReplayIndexError::CorruptState(
            "replay frame event prefix is invalid"
        ))
    ));
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay frame event prefix is invalid"
        ))
    ));
    transaction
        .commit()
        .expect("close checksum-valid malformed-frame read");
}

#[test]
fn v2_d06_integrity_manifest_detects_deleted_whole_block_row() {
    let mut connection = database();
    write_retired(
        &mut connection,
        SOURCE,
        "event-block-deleted",
        0,
        digest("event-block-deleted"),
    )
    .expect("write block record and manifest");
    let deleted = connection
        .execute(
            "DELETE FROM agenturm_v3_replay_blocks
             WHERE source_id = ?1 AND last_event_id = 'event-block-deleted'",
            [SOURCE],
        )
        .expect("delete complete replay block");
    assert_eq!(deleted, 1);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin deleted-block integrity scan");
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay manifest revision count does not match stored records"
        ))
    ));
    transaction.commit().expect("close deleted-block scan");
}

#[test]
fn v2_d06_integrity_manifest_detects_deleted_overflow_row() {
    let mut connection = database();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin overflow integrity fixture");
    for revision in 0..=replay_index::MAX_BLOCK_RECORDS as u32 {
        record_retired_event_in(
            &transaction,
            SOURCE,
            "event-overflow-deleted",
            revision,
            digest(&format!("overflow-deleted-{revision}")),
        )
        .expect("write overflow record and manifest");
    }
    transaction
        .commit()
        .expect("commit overflow integrity fixture");
    let deleted = connection
        .execute(
            "DELETE FROM agenturm_v3_replay_overflow
             WHERE source_id = ?1 AND event_id = 'event-overflow-deleted'
               AND revision = 100",
            [SOURCE],
        )
        .expect("delete one complete overflow row");
    assert_eq!(deleted, 1);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin deleted-overflow integrity scan");
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay manifest revision count does not match stored records"
        ))
    ));
    transaction.commit().expect("close deleted-overflow scan");
}

#[test]
fn v2_d06_integrity_manifest_detects_deleted_whole_overflow_event_group() {
    let mut connection = database();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin whole-overflow-group fixture");
    for event_id in ["event-overflow-kept", "event-overflow-group-deleted"] {
        for revision in 0..=replay_index::MAX_BLOCK_RECORDS as u32 {
            record_retired_event_in(
                &transaction,
                SOURCE,
                event_id,
                revision,
                digest(&format!("{event_id}-{revision}")),
            )
            .expect("write overflow revision and manifest count");
        }
    }
    transaction
        .commit()
        .expect("commit whole-overflow-group fixture");

    let deleted = connection
        .execute(
            "DELETE FROM agenturm_v3_replay_overflow
             WHERE source_id = ?1 AND event_id = 'event-overflow-group-deleted'",
            [SOURCE],
        )
        .expect("delete every revision in one overflow event group");
    assert_eq!(deleted, replay_index::MAX_BLOCK_RECORDS + 1);

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin whole-overflow-group integrity scan");
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay manifest revision count does not match stored records"
        ))
    ));
    transaction
        .commit()
        .expect("close whole-overflow-group integrity scan");
}

#[test]
fn v2_d06_integrity_manifest_rejects_moved_locator_range() {
    let mut connection = database();
    write_retired(
        &mut connection,
        SOURCE,
        "event-locator",
        0,
        digest("event-locator"),
    )
    .expect("write canonical block");
    connection
        .execute(
            "UPDATE agenturm_v3_replay_blocks
             SET first_event_id = 'event-before', last_event_id = 'event-before'
             WHERE source_id = ?1 AND last_event_id = 'event-locator'",
            [SOURCE],
        )
        .expect("move both indexed locators earlier without changing frame");

    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin moved-locator checks");
    assert_eq!(
        prior_event_digest_in(&transaction, SOURCE, "event-locator", 0)
            .expect("ordinary query follows the moved last-event locator"),
        None,
        "moving last_event_id earlier makes the ordinary indexed query miss the frame"
    );
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay frame does not match its exact locator header"
        ))
    ));
    transaction.commit().expect("close moved-locator checks");
}

#[test]
fn v2_d06_integrity_manifest_detects_missing_and_mismatched_counts() {
    let mut connection = database();
    write_retired(
        &mut connection,
        SOURCE,
        "event-manifest-count",
        0,
        digest("event-manifest-count"),
    )
    .expect("write record and manifest");

    for (count, label) in [(0, "undercount"), (2, "overcount")] {
        connection
            .execute(
                "UPDATE agenturm_v3_replay_manifest SET retired_revision_count = ?2
                 WHERE source_id = ?1",
                params![SOURCE, count],
            )
            .expect("tamper manifest count");
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin count integrity scan");
        assert!(
            matches!(
                validate_source_integrity_in(&transaction, SOURCE),
                Err(ReplayIndexError::CorruptState(
                    "replay manifest revision count does not match stored records"
                ))
            ),
            "{label} must fail integrity validation"
        );
        transaction.commit().expect("close count integrity scan");
    }

    connection
        .execute(
            "DELETE FROM agenturm_v3_replay_manifest WHERE source_id = ?1",
            [SOURCE],
        )
        .expect("remove source manifest");
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin missing-manifest scan");
    assert!(matches!(
        validate_source_integrity_in(&transaction, SOURCE),
        Err(ReplayIndexError::CorruptState(
            "replay records are missing their manifest"
        ))
    ));
    transaction.commit().expect("close missing-manifest scan");
}

#[test]
fn v2_d06_growth_reports_exact_retired_and_mandatory_receipt_bytes() {
    const EVENTS_PER_DAY: usize = 256;
    const HORIZONS_DAYS: [usize; 4] = [1, 7, 30, 90];
    let mut measurements = Vec::new();
    for (profile, source, long_events, long_requests) in [
        ("short", "s".to_owned(), false, false),
        ("long", "s".repeat(96), true, true),
    ] {
        let legacy = growth_database(false);
        let mut compact = growth_database(true);
        for day in 1..=HORIZONS_DAYS[HORIZONS_DAYS.len() - 1] {
            let first_event = (day - 1) * EVENTS_PER_DAY;
            seed_growth_rows(
                &legacy,
                &source,
                long_events,
                long_requests,
                first_event,
                EVENTS_PER_DAY,
                false,
            );
            seed_growth_rows(
                &compact,
                &source,
                long_events,
                long_requests,
                first_event,
                EVENTS_PER_DAY,
                true,
            );

            if !HORIZONS_DAYS.contains(&day) {
                continue;
            }

            let events = day * EVENTS_PER_DAY;
            let legacy_retired = dbstat_bytes(
                &legacy,
                &[
                    "agenturm_retired_observations",
                    "sqlite_autoindex_agenturm_retired_observations_1",
                ],
            );
            let compact_replay = dbstat_bytes(
                &compact,
                &[
                    "agenturm_v3_replay_blocks",
                    "agenturm_v3_replay_overflow",
                    "agenturm_v3_replay_manifest",
                ],
            );
            let receipt_names = [
                "agenturm_ingest_receipts",
                "sqlite_autoindex_agenturm_ingest_receipts_1",
                "agenturm_history_batches",
                "sqlite_autoindex_agenturm_history_batches_1",
            ];
            let legacy_receipt_history = dbstat_bytes(&legacy, &receipt_names);
            let compact_receipt_history = dbstat_bytes(&compact, &receipt_names);
            assert_eq!(
                legacy_receipt_history, compact_receipt_history,
                "D06 must not rewrite or compact authoritative receipts/history identities"
            );
            if day == HORIZONS_DAYS[HORIZONS_DAYS.len() - 1] {
                assert!(
                    compact_replay < legacy_retired,
                    "{profile} replay metadata did not shrink: legacy={legacy_retired}, compact={compact_replay}"
                );
            }
            measurements.push((
                profile,
                day,
                events,
                legacy_retired,
                compact_replay,
                compact_receipt_history,
            ));
        }
        let transaction = compact
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("begin final growth integrity check");
        validate_source_integrity_in(&transaction, &source)
            .expect("bounded batch append preserves complete replay coverage");
        transaction
            .commit()
            .expect("close final growth integrity check");
    }

    for (profile, days, events, legacy, replay, mandatory) in measurements {
        eprintln!(
            "v2_d06_growth profile={profile} days={days} events={events} \
             retired_legacy_bytes={legacy} replay_allocation_bytes={replay} \
             retired_legacy_bytes_per_event={:.2} replay_bytes_per_event={:.2} \
             mandatory_receipt_history_bytes={mandatory} mandatory_bytes_per_request={:.2}",
            legacy as f64 / events as f64,
            replay as f64 / events as f64,
            mandatory as f64 / events as f64,
        );
    }
}

fn growth_database(with_replay_index: bool) -> Connection {
    let connection = Connection::open_in_memory().expect("open growth database");
    connection
        .execute_batch(
            "CREATE TABLE agenturm_ingest_receipts (
                 request_id TEXT PRIMARY KEY NOT NULL,
                 source_id TEXT NOT NULL,
                 batch_digest BLOB NOT NULL
                     CHECK(typeof(batch_digest) = 'blob' AND length(batch_digest) = 32),
                 event_count INTEGER NOT NULL CHECK(event_count >= 0)
             );
             CREATE TABLE agenturm_history_batches (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 request_id TEXT NOT NULL UNIQUE,
                 admitted_at_unix_ns INTEGER NOT NULL,
                 FOREIGN KEY(request_id) REFERENCES agenturm_ingest_receipts(request_id)
             );",
        )
        .expect("create mandatory receipt/history controls");
    if with_replay_index {
        connection
            .execute_batch(SCHEMA_FRAGMENT)
            .expect("install replay index schema");
    } else {
        connection
            .execute_batch(
                "CREATE TABLE agenturm_retired_observations (
                     source_id TEXT NOT NULL,
                     event_id TEXT NOT NULL,
                     revision INTEGER NOT NULL CHECK(revision >= 0),
                     event_digest BLOB NOT NULL
                         CHECK(typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                     PRIMARY KEY(source_id, event_id, revision)
                 );",
            )
            .expect("create exact row baseline");
    }
    connection
}

fn seed_growth_rows(
    connection: &Connection,
    source: &str,
    long_events: bool,
    long_requests: bool,
    first_event: usize,
    rows: usize,
    use_replay_index: bool,
) {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin growth seed");
    let mut receipts = transaction
        .prepare(
            "INSERT INTO agenturm_ingest_receipts
                 (request_id, source_id, batch_digest, event_count)
             VALUES (?1, ?2, ?3, 1)",
        )
        .expect("prepare synthetic receipt insert");
    let mut history = transaction
        .prepare(
            "INSERT INTO agenturm_history_batches (request_id, admitted_at_unix_ns)
             VALUES (?1, 1)",
        )
        .expect("prepare synthetic history insert");
    let mut legacy = if use_replay_index {
        None
    } else {
        Some(
            transaction
                .prepare(
                    "INSERT INTO agenturm_retired_observations
                         (source_id, event_id, revision, event_digest)
                     VALUES (?1, ?2, 0, ?3)",
                )
                .expect("prepare baseline retired insert"),
        )
    };
    let mut retired_records = Vec::new();
    for index in first_event..first_event + rows {
        let event_id = if long_events {
            format!("event/{:04}/{}/{index:04}", index / 16, "x".repeat(200))
        } else {
            format!("e{index:08}")
        };
        let request_id = if long_requests {
            format!("r{}-{index:04}", "q".repeat(92))
        } else {
            format!("r{index:08}")
        };
        let event_digest = digest(&format!("synthetic-event-{index}"));
        receipts
            .execute(params![
                request_id,
                source,
                digest(&format!("synthetic-request-{index}")).as_slice()
            ])
            .expect("insert mandatory request receipt");
        history
            .execute([&request_id])
            .expect("insert mandatory history identity");
        if let Some(statement) = legacy.as_mut() {
            statement
                .execute(params![source, event_id, event_digest.as_slice()])
                .expect("insert exact retired row");
        } else {
            retired_records.push(RetiredEvent {
                source_id: source.to_owned(),
                event_id,
                revision: 0,
                event_digest,
            });
        }
    }
    drop((receipts, history, legacy));
    if use_replay_index {
        record_retired_events_in(&transaction, &retired_records)
            .expect("insert compressed exact retired records");
    }
    transaction.commit().expect("commit growth seed");
}

fn dbstat_bytes(connection: &Connection, names: &[&str]) -> u64 {
    let mut total = 0u64;
    for name in names {
        let bytes: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .expect("measure SQLite object pages");
        total += u64::try_from(bytes).expect("non-negative dbstat bytes");
    }
    total
}
