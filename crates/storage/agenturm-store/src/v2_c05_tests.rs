//! Contract, fault, projection, schema and snapshot tests for C05 compact
//! observation admission. These are unit tests of the registered crate-private
//! module so no duplicate module copies are compiled.

use crate::v2_admission::{
    self, AdmissionError, compact_observation_digest, compact_observation_reference,
    compact_source_cursor,
};
use crate::v2_kind;
use crate::v2_receipts::{
    self, AdmissionOutcome, Sha256Digest, batch_digest, event_digest,
    install_schema as install_receipt_schema, retired_observation_digest,
};
use crate::{
    ObservationBatch, ObservationIdentity, ObservationKind, Store, StoredObservation, StoredScope,
};
use agenturm_kernel::{ObservationPosition, ReadSnapshot, RelationshipKind};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SOURCE_A: &str = "fixture.storage-a";
const SOURCE_B: &str = "fixture.storage-b";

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
        let base = Path::new("/tmp/opencode/agenturm-v2-c05-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
    }

    fn db(&self) -> PathBuf {
        self.root.join("history.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_fixture(scratch: &Scratch) -> (Connection, PathBuf) {
    let db = scratch.db();
    let connection = Connection::open(&db).expect("open synthetic compact fixture");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL fixture journal");
    connection
        .pragma_update(None, "synchronous", "FULL")
        .expect("enable full fixture sync");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable fixture foreign keys");
    v2_admission::create_schema(&connection).expect("create compact admission schema");
    v2_admission::validate_schema(&connection).expect("validate compact admission schema");
    (connection, db)
}

#[allow(clippy::too_many_arguments)]
fn obs(
    event_id: &str,
    revision: u32,
    session: Option<&str>,
    worker: Option<&str>,
    turn: Option<&str>,
    operation: Option<&str>,
    observed_at: u64,
    kind: ObservationKind,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: if session.is_some() {
                StoredScope::Session
            } else {
                StoredScope::Source
            },
            session_id: session.map(str::to_owned),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: operation.map(str::to_owned),
        },
        observed_at_unix_ns: observed_at,
        kind,
    }
}

fn activity(event_id: &str, session: &str, observed_at: u64) -> StoredObservation {
    obs(
        event_id,
        0,
        Some(session),
        None,
        None,
        None,
        observed_at,
        ObservationKind::Activity {
            category: "work".to_owned(),
        },
    )
}

fn batch(
    request_id: &str,
    source_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch {
        request_id: request_id.to_owned(),
        source_id: source_id.to_owned(),
        expected_cursor: expected_cursor.map(str::to_owned),
        next_cursor: next_cursor.to_owned(),
        observations,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Counts {
    receipts: i64,
    batches: i64,
    observations: i64,
    retired: i64,
    summaries: i64,
    requests: i64,
    proofs: i64,
    source_keys: i64,
    session_keys: i64,
    retired_checkpoints: i64,
}

fn count_rows(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count fixture rows")
}

fn counts(connection: &Connection) -> Counts {
    Counts {
        receipts: count_rows(connection, "agenturm_ingest_receipts"),
        batches: count_rows(connection, "agenturm_history_batches"),
        observations: count_rows(connection, "agenturm_observations"),
        retired: count_rows(connection, "agenturm_retired_observations"),
        summaries: count_rows(connection, "agenturm_session_summaries"),
        requests: count_rows(connection, "agenturm_request_index"),
        proofs: count_rows(connection, "agenturm_content_cursor_proofs"),
        source_keys: count_rows(connection, "agenturm_v2_source_keys"),
        session_keys: count_rows(connection, "agenturm_v2_session_keys"),
        retired_checkpoints: connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_store_meta
                 WHERE key LIKE 'retired_source_checkpoint:%'",
                [],
                |row| row.get(0),
            )
            .expect("count retired checkpoints"),
    }
}

fn read_rows(
    connection: &Connection,
    snapshot: Option<ReadSnapshot>,
    limit: usize,
) -> Result<(ReadSnapshot, Vec<(String, StoredObservation)>), AdmissionError> {
    v2_admission::query_compact_observations_at_snapshot(connection, snapshot, None, limit)
        .map(|page| (page.snapshot_id, page.observations))
}

fn current_snapshot(connection: &Connection) -> (ReadSnapshot, i64) {
    v2_admission::resolve_compact_snapshot(connection, None).expect("resolve current snapshot")
}

fn v2_proof_cursor() -> String {
    format!(
        "v2:1:2:3:{}:{}:{}:opaque",
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64)
    )
}

fn committed(outcome: AdmissionOutcome) -> (i64, usize) {
    match outcome {
        AdmissionOutcome::Committed { sequence, inserted } => (sequence.get(), inserted),
        AdmissionOutcome::Replay { sequence } => {
            panic!(
                "expected committed admission, got replay at {}",
                sequence.get()
            )
        }
    }
}

#[test]
fn v2_c05_duplicate() {
    let scratch = Scratch::new("duplicate");
    let (mut connection, _db) = open_fixture(&scratch);
    let first = batch(
        "c05-request-duplicate-1",
        SOURCE_A,
        None,
        "c05-cursor-1",
        vec![activity("dup-event", "session-dup", 1_000)],
    );
    let (sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(sequence, 1);
    assert_eq!(inserted, 1);
    let after_first = counts(&connection);
    assert_eq!(
        after_first,
        Counts {
            receipts: 1,
            batches: 1,
            observations: 1,
            retired: 0,
            summaries: 1,
            requests: 0,
            proofs: 0,
            source_keys: 1,
            session_keys: 1,
            retired_checkpoints: 0,
        }
    );
    let snapshot = current_snapshot(&connection);
    let recomputed_digest = batch_digest(
        &first.source_id,
        first.expected_cursor.as_deref(),
        &first.next_cursor,
        &first.observations,
        |observation| (observation.event_id.as_str(), observation.revision),
    )
    .unwrap();

    // Same request and canonical digest: zero writes and no count change.
    assert_eq!(
        v2_admission::admit_compact_batch(&mut connection, &first).unwrap(),
        AdmissionOutcome::Replay {
            sequence: v2_receipts::HistorySequence::new(sequence).unwrap()
        }
    );
    assert_eq!(counts(&connection), after_first);
    assert_eq!(current_snapshot(&connection), snapshot);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("c05-cursor-1")
    );
    let stored_digest: Sha256Digest = connection
        .query_row(
            "SELECT batch_digest FROM agenturm_ingest_receipts WHERE request_id=?1",
            ["c05-request-duplicate-1"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_digest, recomputed_digest);

    // A new request carrying the identical event still changes no event,
    // summary, retired or projection counts; only the receipt/cursor advance.
    let duplicate_new_request = batch(
        "c05-request-duplicate-2",
        SOURCE_A,
        Some("c05-cursor-1"),
        "c05-cursor-2",
        vec![activity("dup-event", "session-dup", 1_000)],
    );
    let (second_sequence, second_inserted) = committed(
        v2_admission::admit_compact_batch(&mut connection, &duplicate_new_request).unwrap(),
    );
    assert_eq!(second_sequence, 2);
    assert_eq!(second_inserted, 0);
    let after_duplicate = counts(&connection);
    assert_eq!(after_duplicate.observations, 1);
    assert_eq!(after_duplicate.summaries, 1);
    assert_eq!(after_duplicate.retired, 0);
    assert_eq!(after_duplicate.requests, 0);
    assert_eq!(after_duplicate.receipts, 2);
    assert_eq!(after_duplicate.batches, 2);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("c05-cursor-2")
    );

    // Positive control: a distinct event increases event and summary counts.
    let distinct = batch(
        "c05-request-duplicate-3",
        SOURCE_A,
        Some("c05-cursor-2"),
        "c05-cursor-3",
        vec![activity("dup-event-2", "session-dup", 1_100)],
    );
    let (_, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &distinct).unwrap());
    assert_eq!(inserted, 1);
    let after_distinct = counts(&connection);
    assert_eq!(after_distinct.observations, 2);
    assert_eq!(after_distinct.summaries, 1);
}

#[test]
fn v2_c05_conflict() {
    let scratch = Scratch::new("conflict");
    let (mut connection, _db) = open_fixture(&scratch);
    let original = activity("conflict-event", "session-conflict", 100);
    let first = batch(
        "c05-request-conflict-1",
        SOURCE_A,
        None,
        "c05-cursor-conflict-1",
        vec![original.clone()],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    let original_digest = event_digest(SOURCE_A, &original).unwrap();
    let before = counts(&connection);
    let snapshot = current_snapshot(&connection);

    // Same event key and revision with changed content digest is rejected.
    let mut changed = activity("conflict-event", "session-conflict", 100);
    changed.kind = ObservationKind::Activity {
        category: "changed".to_owned(),
    };
    let conflicting_event = batch(
        "c05-request-conflict-2",
        SOURCE_A,
        Some("c05-cursor-conflict-1"),
        "c05-cursor-conflict-2",
        vec![changed],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &conflicting_event),
        Err(AdmissionError::EventConflict { event_id }) if event_id == "conflict-event"
    ));
    assert_eq!(counts(&connection), before);
    assert_eq!(current_snapshot(&connection), snapshot);
    assert_eq!(
        compact_observation_digest(&connection, SOURCE_A, "conflict-event", 0).unwrap(),
        Some(original_digest)
    );

    // Reusing a request ID with a changed digest or source conflicts without writes.
    let mut changed_request = first.clone();
    changed_request.next_cursor = "c05-cursor-conflict-changed".to_owned();
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &changed_request),
        Err(AdmissionError::RequestConflict)
    ));
    let mut changed_source = first.clone();
    changed_source.source_id = SOURCE_B.to_owned();
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &changed_source),
        Err(AdmissionError::RequestConflict)
    ));
    assert_eq!(counts(&connection), before);
    assert_eq!(current_snapshot(&connection), snapshot);

    // Positive adversarial control: the same external event ID under another
    // source is a distinct identity and is admitted independently.
    let other_source = batch(
        "c05-request-conflict-3",
        SOURCE_B,
        None,
        "c05-cursor-conflict-b1",
        vec![activity("conflict-event", "session-conflict", 100)],
    );
    let (_, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &other_source).unwrap());
    assert_eq!(inserted, 1);
    let after = counts(&connection);
    assert_eq!(after.observations, 2);
    assert_eq!(after.summaries, 2);
    assert_eq!(after.source_keys, 2);
    assert_eq!(after.session_keys, 2);
}

#[test]
fn v2_c05_revision() {
    let scratch = Scratch::new("revision");
    let (mut connection, _db) = open_fixture(&scratch);
    let first_observation = obs(
        "rev-event",
        0,
        Some("session-rev"),
        None,
        None,
        None,
        1_000,
        ObservationKind::Activity {
            category: "work".to_owned(),
        },
    );
    let first = batch(
        "c05-request-revision-1",
        SOURCE_A,
        None,
        "c05-cursor-rev-1",
        vec![first_observation.clone()],
    );
    let (first_sequence, _) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(first_sequence, 1);
    let (old_snapshot, old_watermark) = current_snapshot(&connection);
    assert_eq!(old_watermark, 1);

    let second_observation = obs(
        "rev-event",
        1,
        Some("session-rev"),
        None,
        None,
        None,
        2_000,
        ObservationKind::Activity {
            category: "corrected".to_owned(),
        },
    );
    let second = batch(
        "c05-request-revision-2",
        SOURCE_A,
        Some("c05-cursor-rev-1"),
        "c05-cursor-rev-2",
        vec![second_observation],
    );
    let (second_sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &second).unwrap());
    assert_eq!(second_sequence, 2);
    assert_eq!(inserted, 1);
    let (new_snapshot, new_watermark) = current_snapshot(&connection);
    assert_eq!(new_watermark, 2);
    assert_ne!(new_snapshot, old_snapshot);

    let old_read = read_rows(&connection, Some(old_snapshot), 16).unwrap();
    assert_eq!(old_read.0, old_snapshot);
    assert_eq!(old_read.1.len(), 1);
    assert_eq!(old_read.1[0].0, SOURCE_A);
    assert_eq!(old_read.1[0].1.event_id, "rev-event");
    assert_eq!(old_read.1[0].1.revision, 0);
    assert_eq!(
        old_read.1[0].1.identity.session_id.as_deref(),
        Some("session-rev")
    );
    assert_eq!(
        old_read.1[0].1.kind,
        ObservationKind::Activity {
            category: "work".to_owned()
        }
    );

    let new_read = read_rows(&connection, Some(new_snapshot), 16).unwrap();
    assert_eq!(new_read.0, new_snapshot);
    assert_eq!(new_read.1.len(), 2);
    assert_eq!(
        new_read
            .1
            .iter()
            .map(|(_, observation)| observation.revision)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert_eq!(
        new_read.1[1].1.kind,
        ObservationKind::Activity {
            category: "corrected".to_owned()
        }
    );
    assert_eq!(counts(&connection).observations, 2);

    assert_eq!(
        compact_observation_reference(&connection, SOURCE_A, "rev-event", 0)
            .unwrap()
            .unwrap()
            .request_id,
        "c05-request-revision-1"
    );
    assert_eq!(
        compact_observation_reference(&connection, SOURCE_A, "rev-event", 1)
            .unwrap()
            .unwrap()
            .request_id,
        "c05-request-revision-2"
    );
    assert_eq!(
        compact_observation_digest(&connection, SOURCE_A, "rev-event", 0).unwrap(),
        Some(event_digest(SOURCE_A, &first_observation).unwrap())
    );

    // Negative control: changing the already admitted revision conflicts.
    let mut conflicting = second.clone();
    conflicting.request_id = "c05-request-revision-3".to_owned();
    conflicting.expected_cursor = Some("c05-cursor-rev-2".to_owned());
    conflicting.next_cursor = "c05-cursor-rev-3".to_owned();
    conflicting.observations[0].kind = ObservationKind::Activity {
        category: "different".to_owned(),
    };
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &conflicting),
        Err(AdmissionError::EventConflict { event_id }) if event_id == "rev-event"
    ));
    assert_eq!(counts(&connection).observations, 2);

    // The old snapshot remains readable after the rejected correction attempt.
    let old_again = read_rows(&connection, Some(old_snapshot), 16).unwrap();
    assert_eq!(old_again.1.len(), 1);
    assert_eq!(old_again.1[0].1.revision, 0);
}

#[test]
fn v2_c05_cursor() {
    let scratch = Scratch::new("cursor");
    let (mut connection, _db) = open_fixture(&scratch);
    let seed = batch(
        "c05-request-cursor-1",
        SOURCE_A,
        None,
        "cursor-1",
        vec![activity("cursor-event-1", "session-cursor", 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    let before = counts(&connection);
    let snapshot = current_snapshot(&connection);

    for expected in [None, Some("wrong-cursor")] {
        let stale = batch(
            "c05-request-cursor-2",
            SOURCE_A,
            expected,
            "cursor-2",
            vec![activity("cursor-event-2", "session-cursor", 200)],
        );
        assert!(matches!(
            v2_admission::admit_compact_batch(&mut connection, &stale),
            Err(AdmissionError::StaleCursor)
        ));
        assert_eq!(counts(&connection), before);
        assert_eq!(current_snapshot(&connection), snapshot);
        assert_eq!(
            compact_source_cursor(&connection, SOURCE_A)
                .unwrap()
                .as_deref(),
            Some("cursor-1")
        );
    }

    // Positive control: the exact current cursor is accepted.
    let fresh = batch(
        "c05-request-cursor-2",
        SOURCE_A,
        Some("cursor-1"),
        "cursor-2",
        vec![activity("cursor-event-2", "session-cursor", 200)],
    );
    let (sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &fresh).unwrap());
    assert_eq!(sequence, 2);
    assert_eq!(inserted, 1);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("cursor-2")
    );

    // Replay is idempotent and does not re-check the now-stale expected cursor.
    let after = counts(&connection);
    let replay = v2_admission::admit_compact_batch(&mut connection, &seed).unwrap();
    assert!(matches!(replay, AdmissionOutcome::Replay { .. }));
    assert_eq!(counts(&connection), after);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("cursor-2")
    );
}

#[test]
fn v2_c05_rollback() {
    let scratch = Scratch::new("rollback");
    let (mut connection, db) = open_fixture(&scratch);
    let seed = batch(
        "c05-request-rollback-seed",
        SOURCE_A,
        None,
        "oldfam:one",
        vec![activity("rollback-seed", "session-rollback-seed", 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    let seeded_counts = counts(&connection);
    let seeded_snapshot = current_snapshot(&connection);
    let seeded_rows = read_rows(&connection, None, 64).unwrap();

    let proof_cursor = v2_proof_cursor();
    let failing = batch(
        "c05-request-rollback-new",
        SOURCE_A,
        Some("oldfam:one"),
        &proof_cursor,
        vec![
            obs(
                "rollback-user",
                0,
                Some("session-rollback-new"),
                None,
                Some("turn-rollback"),
                None,
                200,
                ObservationKind::Message {
                    role: "user".to_owned(),
                },
            ),
            obs(
                "rollback-paused",
                0,
                Some("session-rollback-new"),
                None,
                Some("turn-rollback"),
                None,
                210,
                ObservationKind::Lifecycle {
                    state: "paused".to_owned(),
                    reason_code: Some("codex_approval_request".to_owned()),
                },
            ),
            obs(
                "rollback-activity",
                0,
                Some("session-rollback-new"),
                None,
                Some("turn-rollback"),
                None,
                220,
                ObservationKind::Activity {
                    category: "work".to_owned(),
                },
            ),
        ],
    );

    // Stage the complete batch inside a caller-owned Immediate transaction and
    // verify all writes exist before rolling the transaction back.
    {
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let staged = v2_admission::admit_compact_batch_in(&transaction, &failing).unwrap();
        assert!(matches!(staged, AdmissionOutcome::Committed { .. }));
        let staged_counts = counts(&transaction);
        assert!(staged_counts.receipts > seeded_counts.receipts);
        assert!(staged_counts.batches > seeded_counts.batches);
        assert!(staged_counts.observations > seeded_counts.observations);
        assert!(staged_counts.summaries > seeded_counts.summaries);
        assert!(staged_counts.requests > seeded_counts.requests);
        assert!(staged_counts.proofs > seeded_counts.proofs);
        assert!(staged_counts.session_keys > seeded_counts.session_keys);
        assert!(
            staged_counts.retired_checkpoints > seeded_counts.retired_checkpoints,
            "family change must stage a retired source checkpoint"
        );
        transaction.rollback().unwrap();
    }
    assert_eq!(counts(&connection), seeded_counts);

    // Inject an A04-style pre-commit failure; the Immediate transaction must
    // roll back every staged write.
    {
        let _guard = v2_admission::test_faults::with_faults(
            v2_admission::test_faults::FaultAction::Fail,
            v2_admission::test_faults::FaultAction::None,
        );
        assert!(matches!(
            v2_admission::admit_compact_batch(&mut connection, &failing),
            Err(AdmissionError::InjectedFailure)
        ));
    }
    assert_eq!(counts(&connection), seeded_counts);
    assert_eq!(current_snapshot(&connection), seeded_snapshot);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("oldfam:one")
    );
    assert_eq!(read_rows(&connection, None, 64).unwrap(), seeded_rows);
    let checkpoint_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_store_meta
             WHERE key LIKE 'retired_source_checkpoint:%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(checkpoint_count, 0, "no partial checkpoint after rollback");
    drop(connection);

    // Durability check after reopening the synthetic file.
    let mut reopened = Connection::open(&db).expect("reopen synthetic compact fixture");
    reopened
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable foreign keys on reopen");
    assert_eq!(counts(&reopened), seeded_counts);
    assert_eq!(current_snapshot(&reopened), seeded_snapshot);
    assert_eq!(
        compact_source_cursor(&reopened, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("oldfam:one")
    );

    // Positive control: retrying the same batch commits once and replays cleanly.
    let (sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut reopened, &failing).unwrap());
    assert_eq!(sequence, 2);
    assert_eq!(inserted, 3);
    let committed_counts = counts(&reopened);
    assert_eq!(
        committed_counts,
        Counts {
            receipts: 2,
            batches: 2,
            observations: 4,
            retired: 0,
            summaries: 2,
            requests: 1,
            proofs: 1,
            source_keys: 1,
            session_keys: 2,
            retired_checkpoints: 1,
        }
    );
    assert_eq!(
        compact_source_cursor(&reopened, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some(proof_cursor.as_str())
    );
    let replay = v2_admission::admit_compact_batch(&mut reopened, &failing).unwrap();
    assert_eq!(
        replay,
        AdmissionOutcome::Replay {
            sequence: v2_receipts::HistorySequence::new(2).unwrap()
        }
    );
    assert_eq!(counts(&reopened), committed_counts);
}

#[test]
fn v2_c05_worker() {
    let scratch = Scratch::new("worker");
    let (mut connection, _db) = open_fixture(&scratch);
    let workerless = obs(
        "workerless-activity",
        0,
        Some("session-worker"),
        None,
        Some("turn-1"),
        None,
        500,
        ObservationKind::Activity {
            category: "work".to_owned(),
        },
    );
    let delegated_start = obs(
        "delegated-relationship",
        0,
        Some("session-worker"),
        Some("worker-delegated"),
        None,
        None,
        500,
        ObservationKind::Relationship {
            relationship_kind: RelationshipKind::Delegated,
            parent_session_id: "session-parent".to_owned(),
        },
    );
    let delegated_lifecycle = obs(
        "delegated-lifecycle",
        0,
        Some("session-worker"),
        Some("worker-delegated"),
        Some("turn-1"),
        None,
        510,
        ObservationKind::Lifecycle {
            state: "running".to_owned(),
            reason_code: None,
        },
    );
    let first = batch(
        "c05-request-worker-1",
        SOURCE_A,
        None,
        "cursor-worker-1",
        vec![workerless, delegated_start, delegated_lifecycle],
    );
    let (sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(sequence, 1);
    assert_eq!(inserted, 3);

    let null_workers: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_observations WHERE worker_id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let delegated_workers: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_observations WHERE worker_id = ?1",
            ["worker-delegated"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(null_workers, 1);
    assert_eq!(delegated_workers, 2);

    let code = |event_id: &str| -> (i64, Option<i64>) {
        connection
            .query_row(
                "SELECT kind_code, state_code FROM agenturm_observations
                 WHERE source_key=(SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1)
                   AND event_id=?2 AND revision=0",
                params![SOURCE_A.as_bytes(), event_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(
        code("workerless-activity"),
        (v2_kind::KIND_CODE_ACTIVITY, None)
    );
    assert_eq!(
        code("delegated-relationship"),
        (v2_kind::KIND_CODE_RELATIONSHIP, None)
    );
    assert_eq!(
        code("delegated-lifecycle"),
        (
            v2_kind::KIND_CODE_LIFECYCLE,
            Some(v2_kind::STATE_CODE_RUNNING)
        )
    );

    let (_, rows) = read_rows(&connection, None, 16).unwrap();
    assert_eq!(rows.len(), 3);
    let row = |event_id: &str| {
        rows.iter()
            .find(|(_, observation)| observation.event_id == event_id)
            .map(|(source, observation)| (source.as_str(), observation))
            .unwrap()
    };
    let (source, row_workerless) = row("workerless-activity");
    assert_eq!(source, SOURCE_A);
    assert_eq!(
        row_workerless.identity.session_id.as_deref(),
        Some("session-worker")
    );
    assert_eq!(row_workerless.identity.worker_id, None);
    let (_, row_delegated) = row("delegated-relationship");
    assert_eq!(
        row_delegated.identity.worker_id.as_deref(),
        Some("worker-delegated")
    );
    assert_eq!(
        row_delegated.kind,
        ObservationKind::Relationship {
            relationship_kind: RelationshipKind::Delegated,
            parent_session_id: "session-parent".to_owned(),
        }
    );
    let (_, row_lifecycle) = row("delegated-lifecycle");
    assert_eq!(
        row_lifecycle.identity.worker_id.as_deref(),
        Some("worker-delegated")
    );
    assert_eq!(
        row_lifecycle.kind,
        ObservationKind::Lifecycle {
            state: "running".to_owned(),
            reason_code: None,
        }
    );
    assert_ne!(
        row_workerless.identity.worker_id,
        row_delegated.identity.worker_id
    );

    // Other-source identity collision control: same external session under a
    // second source maps to a distinct internal session key and reverses cleanly.
    let other = batch(
        "c05-request-worker-2",
        SOURCE_B,
        None,
        "cursor-worker-b1",
        vec![activity("workerless-activity", "session-worker", 500)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &other).unwrap());
    let session_keys: Vec<(Vec<u8>, i64)> = connection
        .prepare(
            "SELECT source_id, session_key FROM agenturm_v2_session_keys
             JOIN agenturm_v2_source_keys USING (source_key)
             WHERE session_id=?1 ORDER BY source_id",
        )
        .unwrap()
        .query_map(params![b"session-worker".as_slice()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(session_keys.len(), 2);
    assert_ne!(session_keys[0].1, session_keys[1].1);
    let (_, rows) = read_rows(&connection, None, 16).unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().any(|(source, observation)| {
        source == SOURCE_B && observation.event_id == "workerless-activity"
    }));
}

fn schema_sql(connection: &Connection, name: &str) -> String {
    connection
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type IN ('table','index') AND name=?1",
            [name],
            |row| row.get(0),
        )
        .unwrap()
}

fn required_sql(name: &str) -> &'static str {
    super::SCHEMA_OBJECTS
        .iter()
        .find(|(_, object, _)| *object == name)
        .map(|(_, _, sql)| *sql)
        .unwrap()
}

#[test]
fn v2_c05_schema() {
    let scratch = Scratch::new("schema");
    let (connection, _db) = open_fixture(&scratch);
    let columns: Vec<String> = connection
        .prepare("PRAGMA table_info(agenturm_observations)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        columns,
        vec![
            "source_key",
            "event_id",
            "revision",
            "history_sequence",
            "event_digest",
            "scope",
            "session_key",
            "worker_id",
            "turn_id",
            "operation_id",
            "observed_at_unix_ns",
            "kind_json",
            "kind_code",
            "state_code",
        ]
    );
    for absent in ["source_id", "session_id", "request_id"] {
        assert!(!columns.iter().any(|column| column == absent));
    }
    assert_eq!(v2_kind::OBSERVATION_CODE_VERSION, 1);
    assert_eq!(v2_kind::KIND_CODE_LIFECYCLE, 9);

    // Composition keeps exact C03 receipt/history/retired contracts.
    let c03 = Connection::open_in_memory().unwrap();
    install_receipt_schema(&c03).unwrap();
    for table in [
        "agenturm_ingest_receipts",
        "agenturm_history_batches",
        "agenturm_retired_observations",
    ] {
        assert_eq!(
            schema_sql(&connection, table),
            schema_sql(&c03, table),
            "{table} C03 contract drift"
        );
    }
    assert_ne!(
        schema_sql(&connection, "agenturm_observations"),
        schema_sql(&c03, "agenturm_observations"),
        "compact observations must replace the C03 wide observation table"
    );
    assert_eq!(
        schema_sql(&connection, "agenturm_observations"),
        required_sql("agenturm_observations")
    );
    connection
        .execute(
            "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)",
            params![SOURCE_A.as_bytes()],
        )
        .unwrap();
    let source_key: i64 = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=?1",
            params![SOURCE_A.as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)",
            params![source_key, b"session-schema".as_slice()],
        )
        .unwrap();
    let session_key: i64 = connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys WHERE source_key=?1",
            [source_key],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_ingest_receipts
                (request_id, source_id, batch_digest, event_count)
             VALUES ('schema-request', ?1, ?2, 0)",
            params![SOURCE_A, [0u8; 32].as_slice()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO agenturm_history_batches(sequence, request_id, admitted_at_unix_ns)
             VALUES (1, 'schema-request', 0)",
            [],
        )
        .unwrap();
    let invalid_digest = connection.execute(
        "INSERT INTO agenturm_observations
            (source_key, event_id, revision, history_sequence, event_digest, scope,
             session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
             kind_json, kind_code, state_code)
         VALUES (?1, 'bad-digest', 0, 1, ?2, 'session', ?3, NULL, NULL, NULL, 0,
                 '{\"kind\":\"activity\",\"category\":\"work\"}', 1, NULL)",
        params![source_key, [0u8; 31].as_slice(), session_key],
    );
    assert!(invalid_digest.is_err());
    let invalid_lifecycle = connection.execute(
        "INSERT INTO agenturm_observations
            (source_key, event_id, revision, history_sequence, event_digest, scope,
             session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
             kind_json, kind_code, state_code)
         VALUES (?1, 'bad-state', 0, 1, ?2, 'session', ?3, NULL, NULL, NULL, 0,
                 '{\"kind\":\"lifecycle\",\"state\":\"running\"}', 9, NULL)",
        params![source_key, [0u8; 32].as_slice(), session_key],
    );
    assert!(invalid_lifecycle.is_err());
    let invalid_non_lifecycle_state = connection.execute(
        "INSERT INTO agenturm_observations
            (source_key, event_id, revision, history_sequence, event_digest, scope,
             session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
             kind_json, kind_code, state_code)
         VALUES (?1, 'bad-nonlifecycle', 0, 1, ?2, 'session', ?3, NULL, NULL, NULL, 0,
                 '{\"kind\":\"activity\",\"category\":\"work\"}', 1, 5)",
        params![source_key, [0u8; 32].as_slice(), session_key],
    );
    assert!(invalid_non_lifecycle_state.is_err());
    let invalid_source_scope = connection.execute(
        "INSERT INTO agenturm_observations
            (source_key, event_id, revision, history_sequence, event_digest, scope,
             session_key, worker_id, turn_id, operation_id, observed_at_unix_ns,
             kind_json, kind_code, state_code)
         VALUES (?1, 'bad-source-scope', 0, 1, ?2, 'source', ?3, NULL, NULL, NULL, 0,
                 '{\"kind\":\"activity\",\"category\":\"work\"}', 1, NULL)",
        params![source_key, [0u8; 32].as_slice(), session_key],
    );
    assert!(invalid_source_scope.is_err());
    connection
        .execute_batch("DROP INDEX agenturm_observations_by_session;")
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&connection),
        Err(AdmissionError::CorruptState(_))
    ));

    // Exact SQL validation rejects drifted CHECK, column type/nullability,
    // foreign-key/other table definitions, C03 contracts and missing init rows.
    let drifted_check = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_check).unwrap();
    let compact_sql = required_sql("agenturm_observations");
    let weakened = compact_sql.replace(
        "state_code IS NULL OR state_code > 0",
        "state_code IS NULL OR state_code >= 0",
    );
    assert_ne!(weakened, compact_sql);
    drifted_check
        .execute_batch("PRAGMA foreign_keys = OFF; DROP INDEX agenturm_observations_by_session; DROP TABLE agenturm_observations;")
        .unwrap();
    drifted_check
        .execute_batch(&format!("{weakened};"))
        .unwrap();
    drifted_check
        .execute_batch(
            "CREATE INDEX agenturm_observations_by_session
             ON agenturm_observations (session_key, observed_at_unix_ns, event_id, revision);",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_check),
        Err(AdmissionError::CorruptState(_))
    ));

    let drifted_type = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_type).unwrap();
    drifted_type
        .execute_batch(
            "DROP TABLE agenturm_source_state;
             CREATE TABLE agenturm_source_state (
                 source_id TEXT PRIMARY KEY NOT NULL,
                 cursor BLOB NOT NULL
             );",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_type),
        Err(AdmissionError::CorruptState(_))
    ));

    let drifted_c03 = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_c03).unwrap();
    drifted_c03
        .execute_batch(
            "DROP TABLE agenturm_retired_observations;
             CREATE TABLE agenturm_retired_observations (
                 source_id TEXT NOT NULL,
                 event_id TEXT NOT NULL,
                 revision INTEGER NOT NULL CHECK (revision >= 0),
                 event_digest BLOB NOT NULL
                     CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 31),
                 PRIMARY KEY (source_id, event_id, revision)
             );",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_c03),
        Err(AdmissionError::CorruptState(_))
    ));

    let drifted_fk = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_fk).unwrap();
    drifted_fk
        .execute_batch(
            "DROP TABLE agenturm_content_cursor_proofs;
             CREATE TABLE agenturm_content_cursor_proofs (
                 request_id TEXT PRIMARY KEY NOT NULL,
                 cursor TEXT NOT NULL
             );",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_fk),
        Err(AdmissionError::CorruptState(_))
    ));

    let drifted_nullability = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_nullability).unwrap();
    drifted_nullability
        .execute_batch(
            "DROP TABLE agenturm_store_meta;
             CREATE TABLE agenturm_store_meta (
                 key TEXT PRIMARY KEY NOT NULL,
                 value TEXT
             );",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_nullability),
        Err(AdmissionError::CorruptState(_))
    ));

    let drifted_default = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&drifted_default).unwrap();
    drifted_default
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE agenturm_history_batches;
             CREATE TABLE agenturm_history_batches (
                 sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                 request_id TEXT NOT NULL UNIQUE,
                 admitted_at_unix_ns INTEGER NOT NULL DEFAULT 1
                     CHECK (admitted_at_unix_ns >= 0),
                 FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
             );",
        )
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&drifted_default),
        Err(AdmissionError::CorruptState(_))
    ));

    let missing_init = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&missing_init).unwrap();
    missing_init
        .execute("DELETE FROM agenturm_retention_state", [])
        .unwrap();
    assert!(matches!(
        v2_admission::validate_schema(&missing_init),
        Err(AdmissionError::CorruptState(_))
    ));

    // Schema creation is atomic: a late conflict rolls back C02/C03/C05 DDL.
    let conflicting = Connection::open_in_memory().unwrap();
    conflicting
        .execute_batch(
            "CREATE TABLE agenturm_request_index_state (
                 singleton INTEGER PRIMARY KEY
             );",
        )
        .unwrap();
    assert!(v2_admission::create_schema(&conflicting).is_err());
    let objects: Vec<String> = conflicting
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type IN ('table','index') AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(objects, vec!["agenturm_request_index_state"]);

    let second = Connection::open_in_memory().unwrap();
    v2_admission::create_schema(&second).unwrap();
    assert!(v2_admission::create_schema(&second).is_err());
}

#[test]
fn v2_c05_validation() {
    let scratch = Scratch::new("validation");
    let (mut connection, _db) = open_fixture(&scratch);
    let before = counts(&connection);

    let invalid_request = batch(
        "bad request id",
        SOURCE_A,
        None,
        "cursor-invalid",
        vec![activity("event-invalid-1", "session-invalid", 1)],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &invalid_request),
        Err(AdmissionError::Invalid(_))
    ));

    let invalid_source = batch(
        "c05-request-invalid-2",
        "bad source",
        None,
        "cursor-invalid",
        vec![activity("event-invalid-2", "session-invalid", 1)],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &invalid_source),
        Err(AdmissionError::Invalid(_))
    ));

    let invalid_cursor = batch(
        "c05-request-invalid-3",
        SOURCE_A,
        None,
        "cursor\ncontrol",
        vec![activity("event-invalid-3", "session-invalid", 1)],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &invalid_cursor),
        Err(AdmissionError::Invalid(_))
    ));

    let duplicate_event = batch(
        "c05-request-invalid-4",
        SOURCE_A,
        None,
        "cursor-invalid",
        vec![
            activity("event-invalid-4", "session-invalid", 1),
            activity("event-invalid-4", "session-invalid", 2),
        ],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &duplicate_event),
        Err(AdmissionError::Invalid(_))
    ));

    let invalid_kind = batch(
        "c05-request-invalid-5",
        SOURCE_A,
        None,
        "cursor-invalid",
        vec![obs(
            "event-invalid-5",
            0,
            Some("session-invalid"),
            None,
            None,
            None,
            1,
            ObservationKind::Lifecycle {
                state: "unsupported".to_owned(),
                reason_code: None,
            },
        )],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &invalid_kind),
        Err(AdmissionError::Invalid(_))
    ));

    let oversized = batch(
        "c05-request-invalid-6",
        SOURCE_A,
        None,
        "cursor-invalid",
        (0..2_049)
            .map(|index| {
                activity(
                    &format!("oversized-{index}"),
                    "session-invalid",
                    index as u64,
                )
            })
            .collect(),
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &oversized),
        Err(AdmissionError::Invalid(_))
    ));
    assert_eq!(counts(&connection), before);
    assert_eq!(compact_source_cursor(&connection, SOURCE_A).unwrap(), None);

    // Positive control after all rejections.
    let valid = batch(
        "c05-request-invalid-7",
        SOURCE_A,
        None,
        "cursor-valid",
        vec![activity("event-valid", "session-valid", 1)],
    );
    let (_, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &valid).unwrap());
    assert_eq!(inserted, 1);
}

#[test]
fn v2_c05_projection() {
    let scratch = Scratch::new("projection");
    let (mut connection, _db) = open_fixture(&scratch);
    let cursor_v2 = v2_proof_cursor();
    let first = batch(
        "c05-request-projection-1",
        SOURCE_A,
        None,
        &cursor_v2,
        vec![
            obs(
                "user-msg",
                0,
                Some("session-proj"),
                None,
                Some("turn-1"),
                None,
                100,
                ObservationKind::Message {
                    role: "user".to_owned(),
                },
            ),
            obs(
                "lifecycle-pause",
                0,
                Some("session-proj"),
                Some("worker-a"),
                Some("turn-1"),
                None,
                110,
                ObservationKind::Lifecycle {
                    state: "paused".to_owned(),
                    reason_code: Some("codex_approval_request".to_owned()),
                },
            ),
        ],
    );
    let (first_sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(first_sequence, 1);
    assert_eq!(inserted, 2);

    let (last_activity, observation_count, latest_sequence): (i64, i64, i64) = connection
        .query_row(
            "SELECT last_activity_unix_ns, observation_count, latest_sequence
             FROM agenturm_session_summaries WHERE source_id=?1 AND session_id=?2",
            params![SOURCE_A, "session-proj"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (last_activity, observation_count, latest_sequence),
        (110, 2, 1)
    );
    let (kind, reason, turn, worker, valid_from, valid_until): (
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<i64>,
    ) = connection
        .query_row(
            "SELECT kind, reason, turn_id, worker_id, valid_from, valid_until
             FROM agenturm_request_index
             WHERE source_id=?1 AND session_id=?2 AND event_id=?3",
            params![SOURCE_A, "session-proj", "lifecycle-pause"],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(kind, "approval");
    assert_eq!(reason, "codex_approval_request");
    assert_eq!(turn.as_deref(), Some("turn-1"));
    assert_eq!(worker.as_deref(), Some("worker-a"));
    assert_eq!(valid_from, 1);
    assert_eq!(valid_until, None);
    let expected_proof = format!(
        "v2:1:2:3:{}:{}:{}:",
        "a".repeat(64),
        "b".repeat(64),
        "c".repeat(64)
    );
    let proof: String = connection
        .query_row(
            "SELECT cursor FROM agenturm_content_cursor_proofs WHERE request_id=?1",
            ["c05-request-projection-1"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(proof, expected_proof);

    let second = batch(
        "c05-request-projection-2",
        SOURCE_A,
        Some(&cursor_v2),
        "newfam:2",
        vec![obs(
            "lifecycle-pause",
            1,
            Some("session-proj"),
            Some("worker-a"),
            Some("turn-1"),
            None,
            200,
            ObservationKind::Lifecycle {
                state: "completed".to_owned(),
                reason_code: None,
            },
        )],
    );
    let (second_sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &second).unwrap());
    assert_eq!(second_sequence, 2);
    assert_eq!(inserted, 1);
    let (last_activity, observation_count, latest_sequence): (i64, i64, i64) = connection
        .query_row(
            "SELECT last_activity_unix_ns, observation_count, latest_sequence
             FROM agenturm_session_summaries WHERE source_id=?1 AND session_id=?2",
            params![SOURCE_A, "session-proj"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (last_activity, observation_count, latest_sequence),
        (200, 3, 2)
    );
    let active_requests: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_request_index WHERE valid_until IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(active_requests, 0);
    let closed_until: Option<i64> = connection
        .query_row(
            "SELECT valid_until FROM agenturm_request_index
             WHERE source_id=?1 AND session_id=?2 AND event_id=?3",
            params![SOURCE_A, "session-proj", "lifecycle-pause"],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .unwrap()
        .flatten();
    assert_eq!(closed_until, Some(2));
    let retired_checkpoint: String = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta
             WHERE key='retired_source_checkpoint:v2:fixture.storage-a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(retired_checkpoint, cursor_v2);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("newfam:2")
    );

    // Replay leaves projections and checkpoint byte-identical.
    let before_replay = counts(&connection);
    let replay = v2_admission::admit_compact_batch(&mut connection, &second).unwrap();
    assert_eq!(
        replay,
        AdmissionOutcome::Replay {
            sequence: v2_receipts::HistorySequence::new(2).unwrap()
        }
    );
    assert_eq!(counts(&connection), before_replay);
}

#[test]
fn v2_c05_retention() {
    let scratch = Scratch::new("retention");
    let (mut connection, _db) = open_fixture(&scratch);
    connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns=?1 WHERE singleton=1",
            [500_i64],
        )
        .unwrap();
    let old = obs(
        "ret-old",
        0,
        Some("session-ret"),
        None,
        None,
        None,
        100,
        ObservationKind::Activity {
            category: "work".to_owned(),
        },
    );
    let new = obs(
        "ret-new",
        0,
        Some("session-ret"),
        None,
        None,
        None,
        600,
        ObservationKind::Activity {
            category: "work".to_owned(),
        },
    );
    let first = batch(
        "c05-request-retention-1",
        SOURCE_A,
        None,
        "cursor-ret-1",
        vec![old.clone(), new],
    );
    let (sequence, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(sequence, 1);
    assert_eq!(inserted, 1);
    let after_first = counts(&connection);
    assert_eq!(after_first.observations, 1);
    assert_eq!(after_first.retired, 1);
    assert_eq!(after_first.summaries, 1);
    let (summary_time, summary_count): (i64, i64) = connection
        .query_row(
            "SELECT last_activity_unix_ns, observation_count
             FROM agenturm_session_summaries WHERE source_id=?1 AND session_id=?2",
            params![SOURCE_A, "session-ret"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((summary_time, summary_count), (600, 1));
    let expected_old = event_digest(SOURCE_A, &old).unwrap();
    assert_eq!(
        retired_observation_digest(&connection, SOURCE_A, "ret-old", 0).unwrap(),
        Some(expected_old)
    );
    let (typeof_digest, length_digest): (String, i64) = connection
        .query_row(
            "SELECT typeof(event_digest), length(event_digest)
             FROM agenturm_retired_observations
             WHERE source_id=?1 AND event_id=?2 AND revision=0",
            params![SOURCE_A, "ret-old"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((typeof_digest.as_str(), length_digest), ("blob", 32));
    assert_eq!(
        compact_observation_digest(&connection, SOURCE_A, "ret-old", 0).unwrap(),
        None
    );
    assert_eq!(
        compact_observation_reference(&connection, SOURCE_A, "ret-old", 0).unwrap(),
        None
    );

    // Replay and a new request repeating the retired event do not resurrect or
    // insert observations, and changed retired content conflicts.
    let replay = v2_admission::admit_compact_batch(&mut connection, &first).unwrap();
    assert_eq!(
        replay,
        AdmissionOutcome::Replay {
            sequence: v2_receipts::HistorySequence::new(1).unwrap()
        }
    );
    assert_eq!(counts(&connection), after_first);
    let duplicate_retired = batch(
        "c05-request-retention-2",
        SOURCE_A,
        Some("cursor-ret-1"),
        "cursor-ret-2",
        vec![old],
    );
    let (_, duplicate_inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &duplicate_retired).unwrap());
    assert_eq!(duplicate_inserted, 0);
    let after_duplicate = counts(&connection);
    assert_eq!(after_duplicate.observations, 1);
    assert_eq!(after_duplicate.retired, 1);
    assert_eq!(after_duplicate.receipts, 2);
    assert_eq!(after_duplicate.batches, 2);
    let changed_retired = obs(
        "ret-old",
        0,
        Some("session-ret"),
        None,
        None,
        None,
        100,
        ObservationKind::Activity {
            category: "changed".to_owned(),
        },
    );
    let conflict = batch(
        "c05-request-retention-3",
        SOURCE_A,
        Some("cursor-ret-2"),
        "cursor-ret-3",
        vec![changed_retired],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &conflict),
        Err(AdmissionError::EventConflict { event_id }) if event_id == "ret-old"
    ));
    assert_eq!(counts(&connection), after_duplicate);
    assert_eq!(
        compact_source_cursor(&connection, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("cursor-ret-2")
    );
}

#[test]
fn v2_c05_snapshot() {
    let scratch = Scratch::new("snapshot");
    let (mut connection, _db) = open_fixture(&scratch);
    connection
        .execute_batch(
            "CREATE TABLE agenturm_eval_detail_admissions (
                sequence INTEGER PRIMARY KEY NOT NULL CHECK(sequence > 0),
                trace_source_id TEXT NOT NULL,
                receipt_id TEXT NOT NULL UNIQUE CHECK(length(receipt_id) = 32),
                batch_digest BLOB NOT NULL CHECK(length(batch_digest) = 32)
            );
            INSERT INTO agenturm_eval_detail_admissions
                (sequence, trace_source_id, receipt_id, batch_digest)
            VALUES (5, 'otlp.fixture', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', zeroblob(32));",
        )
        .unwrap();
    let first = batch(
        "c05-request-snapshot-1",
        SOURCE_A,
        None,
        "cursor-snap-1",
        vec![activity("snap-event-1", "session-snap", 100)],
    );
    let (first_sequence, _) =
        committed(v2_admission::admit_compact_batch(&mut connection, &first).unwrap());
    assert_eq!(
        first_sequence, 6,
        "must allocate past eval admission watermark"
    );
    let (first_snapshot, watermark) = current_snapshot(&connection);
    assert_eq!(watermark, 6);
    assert_eq!(first_snapshot.watermark(), 6);

    // A retention offset advances snapshot IDs while preserving the same
    // receipt-head ordering and expiring snapshots below the minimum.
    connection
        .execute(
            "UPDATE agenturm_retention_state SET snapshot_offset=?1, minimum_snapshot_id=?2
             WHERE singleton=1",
            params![10_i64, 16_i64],
        )
        .unwrap();
    let second = batch(
        "c05-request-snapshot-2",
        SOURCE_A,
        Some("cursor-snap-1"),
        "cursor-snap-2",
        vec![activity("snap-event-2", "session-snap", 200)],
    );
    let (second_sequence, _) =
        committed(v2_admission::admit_compact_batch(&mut connection, &second).unwrap());
    assert_eq!(second_sequence, 7);
    let (second_snapshot, second_watermark) = current_snapshot(&connection);
    assert_eq!(second_watermark, 7);
    assert_eq!(second_snapshot.watermark(), 17);
    assert!(matches!(
        v2_admission::resolve_compact_snapshot(&connection, Some(first_snapshot)),
        Err(AdmissionError::ExpiredHistorySnapshot { minimum_snapshot_id })
            if minimum_snapshot_id.watermark() == 16
    ));
    assert!(matches!(
        read_rows(&connection, Some(first_snapshot), 16),
        Err(AdmissionError::ExpiredHistorySnapshot { .. })
    ));
    let current = read_rows(&connection, Some(second_snapshot), 16).unwrap();
    assert_eq!(current.1.len(), 2);
    assert!(matches!(
        v2_admission::resolve_compact_snapshot(&connection, Some(ReadSnapshot::from(18))),
        Err(AdmissionError::Invalid(_))
    ));

    // Read incarnation mismatch refuses a snapshot from another history.
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef')",
            [],
        )
        .unwrap();
    assert!(matches!(
        v2_admission::resolve_compact_snapshot(&connection, Some(second_snapshot)),
        Err(AdmissionError::SnapshotReplaced)
    ));
    let (incarnated, _) = current_snapshot(&connection);
    assert!(incarnated.incarnation().is_some());
    let current = read_rows(&connection, Some(incarnated), 16).unwrap();
    assert_eq!(current.1.len(), 2);

    // Overflow of sequence + retention offset rejects atomically.
    let overflow_scratch = Scratch::new("snapshot-overflow");
    let (mut overflow, _) = open_fixture(&overflow_scratch);
    let seed = batch(
        "c05-request-overflow-1",
        SOURCE_A,
        None,
        "cursor-overflow-1",
        vec![activity("overflow-1", "session-overflow", 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut overflow, &seed).unwrap());
    let offset = i64::MAX - 1;
    overflow
        .execute(
            "UPDATE agenturm_retention_state SET snapshot_offset=?1, minimum_snapshot_id=?1
             WHERE singleton=1",
            [offset],
        )
        .unwrap();
    let (prior_snapshot, prior_watermark) = current_snapshot(&overflow);
    assert_eq!(prior_watermark, 1);
    assert_eq!(prior_snapshot.watermark(), i64::MAX as u64);
    let before = counts(&overflow);
    let overflow_batch = batch(
        "c05-request-overflow-2",
        SOURCE_A,
        Some("cursor-overflow-1"),
        "cursor-overflow-2",
        vec![activity("overflow-2", "session-overflow", 200)],
    );
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut overflow, &overflow_batch),
        Err(AdmissionError::Invalid("history snapshot ID is exhausted"))
    ));
    assert_eq!(counts(&overflow), before);
    assert_eq!(
        compact_source_cursor(&overflow, SOURCE_A)
            .unwrap()
            .as_deref(),
        Some("cursor-overflow-1")
    );
    assert_eq!(
        current_snapshot(&overflow),
        (prior_snapshot, prior_watermark)
    );
}

#[test]
fn v2_c05_reader() {
    let scratch = Scratch::new("reader");
    let (mut writer, db) = open_fixture(&scratch);
    let seed = batch(
        "c05-request-reader-seed",
        SOURCE_A,
        None,
        "reader-cursor-1",
        vec![activity("reader-seed", "session-reader", 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut writer, &seed).unwrap());
    let reader = Connection::open(&db).expect("open synthetic reader connection");
    let (_, rows) = read_rows(&reader, None, 16).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.event_id, "reader-seed");

    let update = batch(
        "c05-request-reader-update",
        SOURCE_A,
        Some("reader-cursor-1"),
        "reader-cursor-2",
        vec![
            activity("reader-new", "session-reader", 200),
            obs(
                "reader-user",
                0,
                Some("session-reader"),
                None,
                Some("turn-reader"),
                None,
                210,
                ObservationKind::Message {
                    role: "user".to_owned(),
                },
            ),
        ],
    );
    let (sequence, inserted) = {
        let transaction = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let staged = v2_admission::admit_compact_batch_in(&transaction, &update).unwrap();
        // Uncommitted staged rows must remain invisible to readers.
        let (_, old_rows) = read_rows(&reader, None, 16).unwrap();
        assert_eq!(old_rows.len(), 1);
        assert_eq!(old_rows[0].1.event_id, "reader-seed");
        assert_eq!(
            compact_source_cursor(&reader, SOURCE_A).unwrap().as_deref(),
            Some("reader-cursor-1")
        );
        assert_eq!(counts(&reader).receipts, 1);
        transaction.commit().unwrap();
        committed(staged)
    };
    assert_eq!(sequence, 2);
    assert_eq!(inserted, 2);
    let (_, new_rows) = read_rows(&reader, None, 16).unwrap();
    assert_eq!(new_rows.len(), 3);
    assert!(new_rows.iter().any(|(_, row)| row.event_id == "reader-new"));
    assert_eq!(
        compact_source_cursor(&reader, SOURCE_A).unwrap().as_deref(),
        Some("reader-cursor-2")
    );
    assert_eq!(counts(&reader).receipts, 2);

    // Post-commit failure reports an error after durable commit; replay is exact.
    let postcommit = batch(
        "c05-request-reader-postcommit",
        SOURCE_A,
        Some("reader-cursor-2"),
        "reader-cursor-3",
        vec![activity("reader-postcommit", "session-reader", 300)],
    );
    let result = {
        let _guard = v2_admission::test_faults::with_faults(
            v2_admission::test_faults::FaultAction::None,
            v2_admission::test_faults::FaultAction::Fail,
        );
        v2_admission::admit_compact_batch(&mut writer, &postcommit)
    };
    assert!(matches!(result, Err(AdmissionError::InjectedFailure)));
    let (_, rows) = read_rows(&reader, None, 16).unwrap();
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .any(|(_, row)| row.event_id == "reader-postcommit")
    );
    assert_eq!(
        compact_source_cursor(&reader, SOURCE_A).unwrap().as_deref(),
        Some("reader-cursor-3")
    );
    let committed_counts = counts(&reader);
    assert_eq!(committed_counts.receipts, 3);
    let replay = v2_admission::admit_compact_batch(&mut writer, &postcommit).unwrap();
    assert_eq!(
        replay,
        AdmissionOutcome::Replay {
            sequence: v2_receipts::HistorySequence::new(3).unwrap()
        }
    );
    assert_eq!(counts(&reader), committed_counts);
}

#[test]
fn v2_c05_projection_corrections() {
    let paused = |session: &str, worker: &str, turn: &str, revision: u32, at: u64| {
        obs(
            "pending-event",
            revision,
            Some(session),
            Some(worker),
            Some(turn),
            None,
            at,
            ObservationKind::Lifecycle {
                state: "paused".to_owned(),
                reason_code: Some("codex_approval_request".to_owned()),
            },
        )
    };
    let request_rows = |connection: &Connection| -> Vec<(String, u32, i64, Option<i64>)> {
        connection
            .prepare(
                "SELECT session_id, revision, valid_from, valid_until
                 FROM agenturm_request_index
                 WHERE source_id=?1 AND event_id='pending-event'
                 ORDER BY valid_from",
            )
            .unwrap()
            .query_map(params![SOURCE_A], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };

    // A -> B pending transition correction moves the active request and
    // closes the superseded session even though the decision endpoint moved
    // to another session.
    let first_scratch = Scratch::new("projection-correction-ab");
    let (mut connection, _db) = open_fixture(&first_scratch);
    let seed = batch(
        "c05-request-corr-1",
        SOURCE_A,
        None,
        "cursor-corr-1",
        vec![paused("session-a", "worker-a", "turn-a", 0, 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    assert_eq!(
        request_rows(&connection),
        vec![("session-a".to_owned(), 0, 1, None)]
    );
    let moved = batch(
        "c05-request-corr-2",
        SOURCE_A,
        Some("cursor-corr-1"),
        "cursor-corr-2",
        vec![paused("session-b", "worker-b", "turn-b", 1, 200)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &moved).unwrap());
    assert_eq!(
        request_rows(&connection),
        vec![
            ("session-a".to_owned(), 0, 1, Some(2)),
            ("session-b".to_owned(), 1, 2, None),
        ]
    );

    // Kind-away-from-request correction in another session still suppresses
    // the old transition row and closes its active interval.
    let kind_scratch = Scratch::new("projection-correction-kind");
    let (mut connection, _db) = open_fixture(&kind_scratch);
    let seed = batch(
        "c05-request-corr-kind-1",
        SOURCE_A,
        None,
        "cursor-corr-kind-1",
        vec![paused("session-a", "worker-a", "turn-a", 0, 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    let away = batch(
        "c05-request-corr-kind-2",
        SOURCE_A,
        Some("cursor-corr-kind-1"),
        "cursor-corr-kind-2",
        vec![obs(
            "pending-event",
            1,
            Some("session-b"),
            Some("worker-b"),
            Some("turn-b"),
            None,
            200,
            ObservationKind::Activity {
                category: "work".to_owned(),
            },
        )],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &away).unwrap());
    assert_eq!(
        request_rows(&connection),
        vec![("session-a".to_owned(), 0, 1, Some(2))]
    );
    let active: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_request_index WHERE valid_until IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(active, 0);

    // A higher revision that is retired at admission never enters compact
    // observations, but must still suppress the older transition row.
    let retired_scratch = Scratch::new("projection-correction-retired");
    let (mut connection, _db) = open_fixture(&retired_scratch);
    let seed = batch(
        "c05-request-corr-ret-1",
        SOURCE_A,
        None,
        "cursor-corr-ret-1",
        vec![paused("session-a", "worker-a", "turn-a", 0, 100)],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns=?1 WHERE singleton=1",
            [500_i64],
        )
        .unwrap();
    let retired_observation = paused("session-b", "worker-b", "turn-b", 1, 100);
    let retired_digest = event_digest(SOURCE_A, &retired_observation).unwrap();
    let retired = batch(
        "c05-request-corr-ret-2",
        SOURCE_A,
        Some("cursor-corr-ret-1"),
        "cursor-corr-ret-2",
        vec![retired_observation],
    );
    let (_, inserted) =
        committed(v2_admission::admit_compact_batch(&mut connection, &retired).unwrap());
    assert_eq!(inserted, 0);
    assert_eq!(counts(&connection).observations, 1);
    assert_eq!(counts(&connection).retired, 1);
    assert_eq!(
        retired_observation_digest(&connection, SOURCE_A, "pending-event", 1).unwrap(),
        Some(retired_digest)
    );
    assert_eq!(
        request_rows(&connection),
        vec![("session-a".to_owned(), 0, 1, Some(2))]
    );
    let active: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_request_index WHERE valid_until IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(active, 0);
}

#[test]
fn v2_c05_snapshot_fence() {
    let scratch = Scratch::new("snapshot-fence");
    let (mut writer, db) = open_fixture(&scratch);
    let seed_observation = activity("fence-seed", "session-fence", 100);
    let seed_digest = event_digest(SOURCE_A, &seed_observation).unwrap();
    let seed = batch(
        "c05-request-fence-seed",
        SOURCE_A,
        None,
        "fence-cursor-1",
        vec![seed_observation],
    );
    committed(v2_admission::admit_compact_batch(&mut writer, &seed).unwrap());
    let reader = Connection::open(&db).unwrap();

    let (trigger_tx, trigger_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
    let writer_thread = thread::spawn(move || {
        if trigger_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            return;
        }
        let result = (|| -> Result<(), String> {
            let transaction = writer
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|error| error.to_string())?;
            let update = batch(
                "c05-request-fence-update",
                SOURCE_A,
                Some("fence-cursor-1"),
                "fence-cursor-2",
                vec![activity("fence-new", "session-fence-new", 200)],
            );
            let admitted = v2_admission::admit_compact_batch_in(&transaction, &update)
                .map_err(|error| error.to_string())?;
            assert!(matches!(
                admitted,
                AdmissionOutcome::Committed { inserted: 1, .. }
            ));
            // Simulate a concurrent retention commit pruning the seed row and
            // advancing the snapshot offset/minimum in the same transaction.
            transaction
                .execute(
                    "INSERT INTO agenturm_retired_observations
                        (source_id, event_id, revision, event_digest)
                     VALUES (?1, 'fence-seed', 0, ?2)",
                    params![SOURCE_A, seed_digest],
                )
                .map_err(|error| error.to_string())?;
            transaction
                .execute(
                    "DELETE FROM agenturm_observations
                     WHERE event_id='fence-seed' AND revision=0",
                    [],
                )
                .map_err(|error| error.to_string())?;
            transaction
                .execute(
                    "DELETE FROM agenturm_session_summaries
                     WHERE source_id=?1 AND session_id='session-fence'",
                    [SOURCE_A],
                )
                .map_err(|error| error.to_string())?;
            transaction
                .execute(
                    "UPDATE agenturm_retention_state
                     SET cutoff_unix_ns=500, snapshot_offset=10,
                         minimum_snapshot_id=12
                     WHERE singleton=1",
                    [],
                )
                .map_err(|error| error.to_string())?;
            transaction.commit().map_err(|error| error.to_string())?;
            Ok(())
        })();
        let _ = done_tx.send(result);
    });

    let writer_result = Arc::new(Mutex::new(None));
    let callback_result = Arc::clone(&writer_result);
    let mut triggered = false;
    reader.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
        if !triggered
            && matches!(
                context.action,
                rusqlite::hooks::AuthAction::Read { table_name, .. }
                    if table_name == "agenturm_observations"
            )
        {
            triggered = true;
            if trigger_tx.send(()).is_ok() {
                match done_rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(result) => {
                        *callback_result.lock().unwrap() = Some(result);
                    }
                    Err(error) => {
                        *callback_result.lock().unwrap() = Some(Err(error.to_string()));
                        return rusqlite::hooks::Authorization::Deny;
                    }
                }
                if callback_result
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(Result::is_err)
                {
                    return rusqlite::hooks::Authorization::Deny;
                }
            }
        }
        rusqlite::hooks::Authorization::Allow
    }));
    let page = v2_admission::query_compact_observations_at_snapshot(&reader, None, None, 16)
        .expect("fenced snapshot read");
    reader
        .authorizer::<fn(rusqlite::hooks::AuthContext<'_>) -> rusqlite::hooks::Authorization>(None);
    writer_thread.join().unwrap();
    assert_eq!(
        writer_result
            .lock()
            .unwrap()
            .as_ref()
            .map(|result| result.is_ok()),
        Some(true)
    );
    assert_eq!(page.snapshot_id.watermark(), 1);
    assert!(!page.has_more);
    assert_eq!(page.observations.len(), 1);
    assert_eq!(page.observations[0].1.event_id, "fence-seed");

    let after = v2_admission::query_compact_observations_at_snapshot(&reader, None, None, 16)
        .expect("post-commit snapshot read");
    assert_eq!(after.snapshot_id.watermark(), 12);
    assert_eq!(after.observations.len(), 1);
    assert_eq!(after.observations[0].1.event_id, "fence-new");
}

#[test]
fn v2_c05_page() {
    let scratch = Scratch::new("page");
    let (mut connection, _db) = open_fixture(&scratch);
    let seed = batch(
        "c05-request-page-1",
        SOURCE_A,
        None,
        "page-cursor-1",
        vec![
            activity("page-1", "session-page", 100),
            activity("page-2", "session-page", 200),
            activity("page-3", "session-page", 300),
        ],
    );
    committed(v2_admission::admit_compact_batch(&mut connection, &seed).unwrap());
    let page =
        v2_admission::query_compact_observations_at_snapshot(&connection, None, None, 2).unwrap();
    assert_eq!(page.snapshot_id.watermark(), 1);
    assert!(page.has_more);
    assert_eq!(
        page.observations
            .iter()
            .map(|(_, observation)| observation.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["page-2", "page-3"]
    );
    let before = ObservationPosition {
        observed_at_unix_ns: 200,
        harness_id: SOURCE_A.to_owned(),
        event_id: "page-2".to_owned(),
        revision: 0,
        snapshot_id: page.snapshot_id,
    };
    let older = v2_admission::query_compact_observations_at_snapshot(
        &connection,
        Some(page.snapshot_id),
        Some(&before),
        2,
    )
    .unwrap();
    assert!(!older.has_more);
    assert_eq!(older.snapshot_id, page.snapshot_id);
    assert_eq!(
        older
            .observations
            .iter()
            .map(|(_, observation)| observation.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["page-1"]
    );
    assert!(matches!(
        v2_admission::query_compact_observations_at_snapshot(&connection, None, Some(&before), 2),
        Err(AdmissionError::Invalid(
            "query cursor snapshot does not match"
        ))
    ));
}

fn measured_object_bytes(connection: &Connection, names: &[&str]) -> i64 {
    let mut total = 0;
    for name in names {
        let bytes: i64 = connection
            .query_row(
                "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        total += bytes;
    }
    total
}

#[test]
fn v2_c05_measure() {
    let scratch = Scratch::new("measure");
    let (mut compact, _db) = open_fixture(&scratch);
    let mut observations = Vec::new();
    for index in 0..256usize {
        let session = format!("session-measure-{:02}-{}", index % 8, "s".repeat(120));
        observations.push(activity(
            &format!("measure-event-{index:04}"),
            &session,
            1_700_000_000_000_000_000 + index as u64,
        ));
    }
    let compact_batch = batch(
        "c05-request-measure-1",
        SOURCE_A,
        None,
        "cursor-measure-1",
        observations.clone(),
    );
    let (_, inserted) =
        committed(v2_admission::admit_compact_batch(&mut compact, &compact_batch).unwrap());
    assert_eq!(inserted, 256);
    let _: (i64, i64, i64) = compact
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    let compact_bytes = measured_object_bytes(
        &compact,
        &[
            "agenturm_observations",
            "agenturm_observations_by_session",
            "agenturm_v2_source_keys",
            "agenturm_v2_source_keys_by_value",
            "agenturm_v2_session_keys",
            "agenturm_v2_session_keys_by_identity",
        ],
    );
    let compact_observation_bytes = measured_object_bytes(
        &compact,
        &["agenturm_observations", "agenturm_observations_by_session"],
    );
    let compact_dictionary_bytes = measured_object_bytes(
        &compact,
        &[
            "agenturm_v2_source_keys",
            "agenturm_v2_source_keys_by_value",
            "agenturm_v2_session_keys",
            "agenturm_v2_session_keys_by_identity",
        ],
    );

    let baseline_path = scratch.root.join("baseline.sqlite");
    let mut baseline_store = Store::open(&baseline_path).expect("open baseline measurement store");
    let baseline_batch = batch(
        "c05-request-measure-1",
        SOURCE_A,
        None,
        "cursor-measure-1",
        observations,
    );
    baseline_store
        .commit_batch(&baseline_batch)
        .expect("commit baseline measurement batch");
    drop(baseline_store);
    let baseline = Connection::open(&baseline_path).expect("open baseline measurement reader");
    let _: (i64, i64, i64) = baseline
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    let baseline_bytes = measured_object_bytes(
        &baseline,
        &["agenturm_observations", "agenturm_observations_by_session"],
    );
    println!(
        "v2_c05_measure 256 rows: compact total={compact_bytes} B (observations={compact_observation_bytes} B, dictionaries={compact_dictionary_bytes} B), baseline={baseline_bytes} B"
    );
    assert!(compact_observation_bytes > 0);
    assert!(compact_dictionary_bytes > 0);
    assert!(
        compact_bytes < baseline_bytes,
        "compact observation+dictionary bytes ({compact_bytes}) must be below baseline ({baseline_bytes})"
    );
}
