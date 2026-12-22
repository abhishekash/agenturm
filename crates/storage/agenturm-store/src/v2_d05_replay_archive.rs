//! D05 regression coverage for admission replay after v4 evidence archival.

use super::{
    AdmissionError, admit_compact_batch_for_format, admit_compact_collection_batch_for_format,
};
use crate::evidence_blocks::{
    self, EvidenceOwner, EvidenceRecord, archive_evidence_records_with_assignments_in,
};
use crate::evidence_locator::{self, LocatorState};
use crate::v2_admission;
use crate::v2_receipts::{self, AdmissionOutcome};
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind, StoredObservation,
    StoredScope,
};
use rusqlite::{Connection, params};

const SOURCE: &str = "fixture.d05";
const SESSION: &str = "d05-session";

#[derive(Clone, Copy)]
enum FixtureFormat {
    V3,
    V4,
}

fn observation(category: &str) -> StoredObservation {
    observation_at_revision(0, category)
}

fn observation_at_revision(revision: u32, category: &str) -> StoredObservation {
    StoredObservation {
        event_id: "d05-event".to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(SESSION.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 42,
        kind: ObservationKind::Activity {
            category: category.to_owned(),
        },
    }
}

fn batch(
    expected_cursor: Option<&str>,
    next_cursor: &str,
    event: StoredObservation,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        SOURCE,
        expected_cursor.map(str::to_owned),
        next_cursor,
        vec![event],
    )
    .expect("construct deterministic D05 batch")
}

fn database(format: FixtureFormat) -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic D05 database");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable synthetic foreign keys");
    v2_admission::create_schema(&connection).expect("install C05 schema");
    crate::v2_indexes::install_indexes(&connection).expect("install C06 indexes");
    crate::v2_projections::install_projection_schema(&connection).expect("install C09 schema");

    for fragment in [
        evidence_blocks::SCHEMA_FRAGMENT,
        crate::replay_index::SCHEMA_FRAGMENT,
        crate::work_summary::SCHEMA_FRAGMENT,
        crate::usage_rollup::USAGE_ROLLUP_SCHEMA_FRAGMENT,
        crate::host_rollup::HOST_ROLLUP_SCHEMA_FRAGMENT,
    ] {
        connection
            .execute_batch(fragment)
            .expect("install compact format-v3 schema");
    }
    if matches!(format, FixtureFormat::V4) {
        connection
            .execute_batch(evidence_locator::SCHEMA_FRAGMENT)
            .expect("install compact format-v4 locator schema");
    }
    connection
}

fn admit_initial(
    format: FixtureFormat,
) -> (Connection, ObservationBatch, v2_receipts::HistorySequence) {
    let mut connection = database(format);
    let initial = batch(None, "cursor-one", observation("work"));
    let outcome = admit_compact_batch_for_format(
        &mut connection,
        &initial,
        true,
        true,
        matches!(format, FixtureFormat::V4),
        false,
    )
    .expect("admit initial observation");
    let sequence = match outcome {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("initial observation must be admitted"),
    };
    (connection, initial, sequence)
}

fn archive_and_remove_hot_observation(connection: &mut Connection, event: &StoredObservation) {
    let transaction = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .expect("begin synthetic archive transaction");
    let source_key = crate::v2_identity::lookup_source(&transaction, SOURCE)
        .expect("lookup source key")
        .expect("source key exists")
        .sql_value();
    let locator = evidence_locator::lookup_locator_in(
        &transaction,
        source_key,
        Some(SESSION),
        &event.event_id,
        event.revision,
        None,
        None,
        None,
    )
    .expect("read hot locator")
    .expect("hot locator exists");
    assert_eq!(locator.state, LocatorState::Hot);

    let owner = EvidenceOwner::new(SOURCE, Some(SESSION.to_owned()), "d05-test-domain")
        .expect("build synthetic archive owner");
    let record_bytes = b"synthetic archived D05 evidence".to_vec();
    let archived = archive_evidence_records_with_assignments_in(
        &transaction,
        &[EvidenceRecord::new(
            owner,
            event.observed_at_unix_ns,
            record_bytes.clone(),
        )],
        100,
    )
    .expect("archive synthetic D05 evidence");
    assert_eq!(archived.report.archived_records, 1);
    let assignment = archived
        .assignments
        .first()
        .expect("archived record has an exact slot assignment");
    assert!(
        evidence_locator::set_locator_archive_in(
            &transaction,
            locator.source_key,
            &locator.event_id,
            locator.revision,
            locator.history_sequence,
            locator.event_digest,
            assignment.block_id,
            u8::try_from(assignment.slot).expect("archive slot fits u8"),
            &record_bytes,
        )
        .expect("transition exact locator to archive")
    );
    assert_eq!(
        transaction
            .execute(
                "DELETE FROM agenturm_observations
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_key, event.event_id, i64::from(event.revision)],
            )
            .expect("remove compacted hot observation"),
        1
    );
    transaction.commit().expect("commit synthetic archive");
}

fn admission_counts(connection: &Connection) -> (i64, i64, i64, i64) {
    let count = |table: &str| {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count admission rows")
    };
    (
        count("agenturm_ingest_receipts"),
        count("agenturm_history_batches"),
        count("agenturm_observations"),
        count("agenturm_source_state"),
    )
}

fn replay_batch(event: StoredObservation) -> ObservationBatch {
    batch(Some("cursor-one"), "cursor-two", event)
}

#[test]
fn v2_d05_replay_archive_same_digest_is_zero_write_with_authoritative_receipt() {
    let (mut connection, initial, sequence) = admit_initial(FixtureFormat::V4);
    let replayed_event = initial.observations[0].clone();
    archive_and_remove_hot_observation(&mut connection, &replayed_event);

    let counts_before = admission_counts(&connection);
    let locator_count_before = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_v4_observation_locators",
            [],
            |row| row.get::<_, i64>(0),
        )
        .expect("count archived locator");
    let block_count_before = connection
        .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect("count archived blocks");
    let replay = replay_batch(replayed_event);

    assert_eq!(
        admit_compact_collection_batch_for_format(
            &mut connection,
            &replay,
            None,
            true,
            true,
            true,
            true,
            false,
        )
        .expect("replay archived event"),
        CommitOutcome::Replay
    );

    assert_eq!(admission_counts(&connection), counts_before);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_v4_observation_locators",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("recount archived locator"),
        locator_count_before
    );
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_evidence_blocks", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("recount archived blocks"),
        block_count_before
    );
    let receipt = v2_receipts::receipt_for_request(&connection, &initial.request_id)
        .expect("read authoritative receipt")
        .expect("initial receipt remains authoritative");
    assert_eq!(receipt.source_id, SOURCE);
    assert_eq!(
        v2_receipts::history_sequence_for_request(&connection, &initial.request_id)
            .expect("read authoritative receipt sequence"),
        Some(sequence)
    );
}

#[test]
fn v2_d05_replay_archive_different_digest_is_event_conflict() {
    let (mut connection, _, _) = admit_initial(FixtureFormat::V4);
    let original = observation("work");
    archive_and_remove_hot_observation(&mut connection, &original);

    let counts_before = admission_counts(&connection);
    let mut changed = original;
    changed.kind = ObservationKind::Activity {
        category: "different-work".to_owned(),
    };
    assert!(matches!(
        admit_compact_collection_batch_for_format(
            &mut connection,
            &replay_batch(changed),
            None,
            true,
            true,
            true,
            true,
            false,
        ),
        Err(AdmissionError::EventConflict { event_id }) if event_id == "d05-event"
    ));
    assert_eq!(admission_counts(&connection), counts_before);
}

#[test]
fn v2_d05_replay_archive_hot_row_still_uses_existing_duplicate_path() {
    let (mut connection, initial, _) = admit_initial(FixtureFormat::V4);
    let counts_before = admission_counts(&connection);

    assert_eq!(
        admit_compact_collection_batch_for_format(
            &mut connection,
            &replay_batch(initial.observations[0].clone()),
            None,
            true,
            true,
            true,
            true,
            false,
        )
        .expect("replay retained hot event"),
        CommitOutcome::Replay
    );
    assert_eq!(admission_counts(&connection), counts_before);
}

#[test]
fn v2_d05_replay_archive_missing_hot_row_with_hot_locator_fails_closed() {
    let (mut connection, initial, _) = admit_initial(FixtureFormat::V4);
    let source_key = crate::v2_identity::lookup_source(&connection, SOURCE)
        .expect("lookup source key")
        .expect("source key exists")
        .sql_value();
    assert_eq!(
        connection
            .execute(
                "DELETE FROM agenturm_observations
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_key, "d05-event", 0],
            )
            .expect("remove hot row without changing its locator"),
        1
    );
    let counts_before = admission_counts(&connection);

    assert!(matches!(
        admit_compact_collection_batch_for_format(
            &mut connection,
            &replay_batch(initial.observations[0].clone()),
            None,
            true,
            true,
            true,
            true,
            false,
        ),
        Err(AdmissionError::Locator(
            evidence_locator::EvidenceLocatorError::CorruptState(_)
        ))
    ));
    assert_eq!(admission_counts(&connection), counts_before);
}

#[test]
fn v2_d05_replay_archive_older_retired_revision_replays_original_receipt() {
    let mut connection = database(FixtureFormat::V4);
    connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 100 WHERE singleton = 1",
            [],
        )
        .expect("set synthetic cutoff for expired v4 revisions");
    let initial_event = observation_at_revision(1, "original");
    let initial = batch(None, "cursor-one", initial_event.clone());
    let initial_sequence =
        match admit_compact_batch_for_format(&mut connection, &initial, true, true, true, false)
            .expect("admit expired revision one")
        {
            AdmissionOutcome::Committed { sequence, inserted } => {
                assert_eq!(inserted, 0);
                sequence
            }
            AdmissionOutcome::Replay { .. } => panic!("revision one must be admitted"),
        };

    let correction = batch(
        Some("cursor-one"),
        "cursor-two",
        observation_at_revision(2, "correction"),
    );
    assert!(matches!(
        admit_compact_batch_for_format(&mut connection, &correction, true, true, true, false)
            .expect("admit expired correction at revision two"),
        AdmissionOutcome::Committed { inserted: 0, .. }
    ));

    let projected_revision: i64 = connection
        .query_row(
            "SELECT revision FROM agenturm_retired_observations
             WHERE source_id = ?1 AND event_id = ?2",
            params![SOURCE, initial_event.event_id],
            |row| row.get(0),
        )
        .expect("read latest retired projection");
    assert_eq!(projected_revision, 2);
    let original_digest = v2_receipts::event_digest(SOURCE, &initial_event)
        .expect("compute original admission digest");
    let transaction = connection
        .transaction()
        .expect("begin exact older-revision replay lookup");
    assert_eq!(
        crate::replay_index::prior_event_digest_in(
            &transaction,
            SOURCE,
            &initial_event.event_id,
            initial_event.revision,
        )
        .expect("read exact older revision from D06"),
        Some(*original_digest.as_bytes())
    );
    transaction
        .commit()
        .expect("finish older-revision replay lookup");

    let counts_before_replay = admission_counts(&connection);
    let changes_before_replay = connection.total_changes();
    assert_eq!(
        admit_compact_batch_for_format(&mut connection, &initial, true, true, true, false)
            .expect("replay original revision-one request"),
        AdmissionOutcome::Replay {
            sequence: initial_sequence
        }
    );
    assert_eq!(admission_counts(&connection), counts_before_replay);
    assert_eq!(connection.total_changes(), changes_before_replay);
    assert_eq!(
        v2_receipts::history_sequence_for_request(&connection, &initial.request_id)
            .expect("read original authoritative receipt sequence"),
        Some(initial_sequence)
    );
}

#[test]
fn v2_d05_replay_archive_v3_without_locator_table_is_unaffected() {
    let (mut connection, initial, _) = admit_initial(FixtureFormat::V3);
    let locator_tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema
             WHERE type = 'table' AND name = 'agenturm_v4_observation_locators'",
            [],
            |row| row.get(0),
        )
        .expect("check v3 locator table absence");
    assert_eq!(locator_tables, 0);
    let counts_before = admission_counts(&connection);

    assert_eq!(
        admit_compact_collection_batch_for_format(
            &mut connection,
            &replay_batch(initial.observations[0].clone()),
            None,
            true,
            true,
            true,
            false,
            false,
        )
        .expect("replay v3 hot event without v4 locator schema"),
        CommitOutcome::Replay
    );
    assert_eq!(admission_counts(&connection), counts_before);
}
