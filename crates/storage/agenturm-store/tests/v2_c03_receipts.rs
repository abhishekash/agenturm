//! Contract tests for C03 compact batch references and SHA-256 digests.

#[path = "../src/v2_receipts.rs"]
mod v2_receipts;

use agenturm_store::{
    ObservationBatch, ObservationIdentity, ObservationKind, Store, StoredObservation, StoredScope,
};
use rusqlite::{Connection, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use v2_receipts::{
    AdmissionOutcome, BatchRecord, CompactBatchAdmission, CompactObservation, CompactScope,
    HistorySequence, ObservationReference, ReceiptError, ReceiptRecord, RecordOutcome,
    Sha256Digest, admit_compact_batch, batch_digest, batch_digest_input, batch_for_request,
    batch_for_sequence, event_digest, event_digest_input, history_sequence_for_request,
    install_schema, legacy_hex_digest, observation_digest, observation_reference,
    receipt_for_request, record_history_batch, record_history_batch_with_sequence, record_receipt,
    record_retired_observation, request_id_for_sequence, retired_observation_digest, sha256_digest,
};

const SHA256_EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const SHA256_LONG: &str = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";

#[derive(Serialize)]
struct LegacyDigestInput<'a> {
    source_id: &'a str,
    expected_cursor: &'a Option<String>,
    next_cursor: &'a str,
    observations: &'a [StoredObservation],
}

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
        let base = Path::new("/tmp/opencode/agenturm-v2-c03-tests");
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

fn decode_hex(encoded: &str) -> Vec<u8> {
    assert_eq!(encoded.len() % 2, 0);
    encoded
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = (pair[0] as char).to_digit(16).expect("hex high nibble");
            let low = (pair[1] as char).to_digit(16).expect("hex low nibble");
            ((high << 4) | low) as u8
        })
        .collect()
}

fn stored_observation(
    event_id: &str,
    revision: u32,
    session: &str,
    observed_at: u64,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: observed_at,
        kind: ObservationKind::Activity {
            category: "work".to_owned(),
        },
    }
}

fn compact_observation(
    event_id: &str,
    revision: u32,
    event_digest: Sha256Digest,
    session: &str,
    observed_at: i64,
) -> CompactObservation {
    CompactObservation {
        event_id: event_id.to_owned(),
        revision,
        event_digest,
        scope: CompactScope::Session,
        session_id: Some(session.to_owned()),
        worker_id: None,
        turn_id: None,
        operation_id: None,
        observed_at_unix_ns: observed_at,
        kind_json: "{\"kind\":\"activity\",\"category\":\"work\"}".to_owned(),
    }
}

fn compact_admission(
    request_id: &str,
    source_id: &str,
    batch_digest: Sha256Digest,
    admitted_at_unix_ns: i64,
    observations: Vec<CompactObservation>,
) -> CompactBatchAdmission {
    CompactBatchAdmission {
        request_id: request_id.to_owned(),
        source_id: source_id.to_owned(),
        batch_digest,
        admitted_at_unix_ns,
        observations,
    }
}

fn v2_connection() -> Connection {
    let connection = Connection::open_in_memory().expect("open in-memory V2 fixture");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable foreign keys");
    install_schema(&connection).expect("install C03 schema fragment");
    connection
}

fn table_counts(connection: &Connection) -> (i64, i64, i64, i64) {
    let count = |table: &str| -> i64 {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count fixture rows")
    };
    (
        count("agenturm_ingest_receipts"),
        count("agenturm_history_batches"),
        count("agenturm_observations"),
        count("agenturm_retired_observations"),
    )
}

fn column_names(connection: &Connection, table: &str) -> Vec<String> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
        .expect("prepare table info");
    statement
        .query_map([], |row| row.get::<_, String>(1))
        .expect("query table info")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect table info")
}

#[test]
fn v2_c03_known() {
    assert_eq!(Sha256Digest::BYTE_LEN, 32);
    assert_eq!(Sha256Digest::LEGACY_HEX_LEN, 64);
    for (input, expected_hex) in [
        (b"".as_slice(), SHA256_EMPTY),
        (b"abc".as_slice(), SHA256_ABC),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".as_slice(),
            SHA256_LONG,
        ),
    ] {
        let expected = decode_hex(expected_hex);
        let digest = sha256_digest(input);
        assert_eq!(digest.as_bytes().as_slice(), expected.as_slice());
        assert_eq!(digest.as_slice(), expected.as_slice());
        let expected_array: [u8; 32] = expected.as_slice().try_into().expect("32 digest bytes");
        assert_eq!(digest.into_bytes(), expected_array);
        assert_eq!(digest.to_legacy_hex(), expected_hex);
        assert_eq!(legacy_hex_digest(input), expected_hex);
        assert_eq!(
            Sha256Digest::from_bytes(&expected).expect("exact digest bytes"),
            digest
        );
        assert_eq!(
            Sha256Digest::from_legacy_hex(expected_hex).expect("canonical legacy hex"),
            digest
        );
        assert!(Sha256Digest::from_bytes(&expected[..31]).is_err());
        assert!(Sha256Digest::from_bytes(&[expected.as_slice(), &[0]].concat()).is_err());
        assert_ne!(sha256_digest(&[input, b"different"].concat()), digest);
    }

    // Canonical batch/event digest input must match the legacy store's
    // serialization, sorting and SHA-256 digest bytes exactly.
    let scratch = Scratch::new("known");
    let path = scratch.root.join("legacy.sqlite");
    let observations = vec![
        stored_observation("c03-event-b", 0, "c03-session", 1_700_000_000_000_000_002),
        stored_observation("c03-event-a", 1, "c03-session", 1_700_000_000_000_000_001),
        stored_observation("c03-event-a", 0, "c03-session", 1_700_000_000_000_000_000),
    ];
    let batch = ObservationBatch::new_deterministic(
        "harness.c03-fixture",
        None,
        "c03-cursor-next",
        observations,
    )
    .expect("build deterministic legacy batch");
    let legacy_request_digest = Sha256Digest::from_legacy_hex(&batch.request_id)
        .expect("legacy deterministic request ID is canonical SHA-256 hex");

    let computed_input = batch_digest_input(
        &batch.source_id,
        batch.expected_cursor.as_deref(),
        &batch.next_cursor,
        &batch.observations,
        |observation| (observation.event_id.as_str(), observation.revision),
    )
    .expect("encode canonical batch digest input");
    let mut sorted_observations = batch.observations.clone();
    sorted_observations.sort_by(|left, right| {
        left.event_id
            .cmp(&right.event_id)
            .then(left.revision.cmp(&right.revision))
    });
    let expected_input = serde_json::to_vec(&LegacyDigestInput {
        source_id: &batch.source_id,
        expected_cursor: &batch.expected_cursor,
        next_cursor: &batch.next_cursor,
        observations: &sorted_observations,
    })
    .expect("encode expected canonical input");
    assert_eq!(computed_input, expected_input);
    assert_eq!(
        batch_digest(
            &batch.source_id,
            batch.expected_cursor.as_deref(),
            &batch.next_cursor,
            &batch.observations,
            |observation| (observation.event_id.as_str(), observation.revision),
        )
        .expect("compute batch digest"),
        legacy_request_digest
    );
    let mut legacy_sha = Sha256::new();
    legacy_sha.update(&computed_input);
    let legacy_digest_bytes: [u8; 32] = legacy_sha.finalize().into();
    assert_eq!(legacy_request_digest.as_bytes(), &legacy_digest_bytes);

    let mut store = Store::open(&path).expect("open synthetic legacy store");
    let outcome = store.commit_batch(&batch).expect("commit legacy batch");
    assert_eq!(
        outcome,
        agenturm_store::CommitOutcome::Committed { inserted: 3 }
    );
    drop(store);

    let connection = Connection::open(&path).expect("open legacy store fixture");
    let stored_receipt: String = connection
        .query_row(
            "SELECT batch_digest FROM agenturm_ingest_receipts WHERE request_id = ?1",
            [&batch.request_id],
            |row| row.get(0),
        )
        .expect("read legacy batch digest");
    assert_eq!(stored_receipt, batch.request_id);
    assert_eq!(
        Sha256Digest::from_legacy_hex(&stored_receipt).expect("legacy receipt hex"),
        legacy_request_digest
    );
    for observation in &batch.observations {
        let stored_event_hex: String = connection
            .query_row(
                "SELECT event_digest FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
                params![
                    &batch.source_id,
                    &observation.event_id,
                    i64::from(observation.revision)
                ],
                |row| row.get(0),
            )
            .expect("read legacy event digest");
        let computed_event =
            event_digest(&batch.source_id, observation).expect("compute canonical event digest");
        let encoded_event = event_digest_input(&batch.source_id, observation)
            .expect("encode canonical event digest input");
        let mut event_sha = Sha256::new();
        event_sha.update(&encoded_event);
        let event_bytes: [u8; 32] = event_sha.finalize().into();
        assert_eq!(computed_event.as_bytes(), &event_bytes);
        assert_eq!(computed_event.to_legacy_hex(), stored_event_hex);
        assert_eq!(
            Sha256Digest::from_legacy_hex(&stored_event_hex).expect("legacy event hex"),
            computed_event
        );
    }

    // Raw 32-byte digests sort in the same order as canonical legacy hex.
    let ordering_digests = vec![
        sha256_digest(b"c03-order-a"),
        sha256_digest(b"c03-order-b"),
        sha256_digest(b"c03-order-c"),
        sha256_digest(b"c03-order-d"),
    ];
    let mut bytes_order = ordering_digests.clone();
    bytes_order.sort();
    let mut hex_order = ordering_digests.clone();
    hex_order.sort_by_key(|digest| digest.to_legacy_hex());
    assert_eq!(bytes_order, hex_order);
    let fixture = Connection::open_in_memory().expect("open ordering fixture");
    install_schema(&fixture).expect("install schema fragment");
    for (index, digest) in ordering_digests.iter().enumerate() {
        record_receipt(
            &fixture,
            &ReceiptRecord {
                request_id: format!("c03-order-{index}"),
                source_id: "harness.c03-fixture".to_owned(),
                batch_digest: *digest,
                event_count: 0,
            },
        )
        .expect("record ordering receipt");
    }
    let sqlite_order = fixture
        .prepare("SELECT batch_digest FROM agenturm_ingest_receipts ORDER BY batch_digest")
        .expect("prepare BLOB order query")
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .expect("query BLOB order")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect BLOB order");
    let expected_order = bytes_order
        .iter()
        .map(|digest| digest.as_slice().to_vec())
        .collect::<Vec<_>>();
    assert_eq!(sqlite_order, expected_order);
}

#[test]
fn v2_c03_replay() {
    let mut connection = v2_connection();
    let batch_digest = sha256_digest(b"c03-replay-batch");
    let event_digest_value = sha256_digest(b"c03-replay-event");
    let admission = compact_admission(
        "c03-request-replay",
        "harness.c03-fixture",
        batch_digest,
        1_700_000_000_000_000_000,
        vec![compact_observation(
            "c03-replay-event-a",
            0,
            event_digest_value,
            "c03-session",
            1_700_000_000_000_000_000,
        )],
    );
    let first = admit_compact_batch(&mut connection, &admission).expect("first admission");
    let sequence = match first {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("first admission must insert"),
    };
    assert_eq!(first.inserted(), 1);
    assert!(!first.replayed());
    let after_first = table_counts(&connection);
    assert_eq!(after_first, (1, 1, 1, 0));

    // Stored representation is exact BLOB bytes; observations reference the
    // unique history sequence rather than repeating the request string.
    let (digest_type, digest_length, stored_digest): (String, i64, Vec<u8>) = connection
        .query_row(
            "SELECT typeof(batch_digest), length(batch_digest), batch_digest
             FROM agenturm_ingest_receipts WHERE request_id = ?1",
            ["c03-request-replay"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("inspect stored receipt digest");
    assert_eq!(digest_type, "blob");
    assert_eq!(digest_length, 32);
    assert_eq!(stored_digest, batch_digest.as_slice());
    let observation_columns = column_names(&connection, "agenturm_observations");
    assert!(observation_columns.contains(&"history_sequence".to_owned()));
    assert!(!observation_columns.contains(&"request_id".to_owned()));
    let (history_sequence, event_type, event_length, stored_event_digest): (
        i64,
        String,
        i64,
        Vec<u8>,
    ) = connection
        .query_row(
            "SELECT history_sequence, typeof(event_digest), length(event_digest), event_digest
             FROM agenturm_observations WHERE source_id = ?1 AND event_id = ?2 AND revision = 0",
            ["harness.c03-fixture", "c03-replay-event-a"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("inspect stored observation reference");
    assert_eq!(history_sequence, sequence.get());
    assert_eq!(event_type, "blob");
    assert_eq!(event_length, 32);
    assert_eq!(stored_event_digest, event_digest_value.as_slice());

    // External request identity and receipt lookup remain preserved.
    let receipt = receipt_for_request(&connection, "c03-request-replay")
        .expect("lookup receipt")
        .expect("receipt exists");
    assert_eq!(receipt.request_id, "c03-request-replay");
    assert_eq!(receipt.source_id, "harness.c03-fixture");
    assert_eq!(receipt.batch_digest, batch_digest);
    assert_eq!(receipt.event_count, 1);
    assert_eq!(
        history_sequence_for_request(&connection, "c03-request-replay").expect("lookup sequence"),
        Some(sequence)
    );
    assert_eq!(
        request_id_for_sequence(&connection, sequence).expect("lookup request"),
        Some("c03-request-replay".to_owned())
    );
    let reference =
        observation_reference(&connection, "harness.c03-fixture", "c03-replay-event-a", 0)
            .expect("lookup observation reference")
            .expect("observation reference exists");
    assert_eq!(
        reference,
        ObservationReference {
            history_sequence: sequence,
            request_id: "c03-request-replay".to_owned(),
        }
    );
    assert_eq!(
        observation_digest(&connection, "harness.c03-fixture", "c03-replay-event-a", 0)
            .expect("lookup observation digest"),
        Some(event_digest_value)
    );
    assert_eq!(
        batch_for_sequence(&connection, sequence)
            .expect("lookup batch by sequence")
            .expect("batch exists")
            .admitted_at_unix_ns,
        1_700_000_000_000_000_000
    );
    assert_eq!(
        batch_for_request(&connection, "c03-request-replay")
            .expect("lookup batch by request")
            .expect("batch exists")
            .sequence,
        sequence
    );

    // Same request + digest (even with a different timestamp request field)
    // inserts zero rows and reuses the original sequence.
    let replay = admit_compact_batch(&mut connection, &admission).expect("replay admission");
    assert_eq!(replay, AdmissionOutcome::Replay { sequence });
    assert_eq!(replay.inserted(), 0);
    assert!(replay.replayed());
    assert_eq!(replay.sequence(), sequence);
    let replay_new_timestamp = CompactBatchAdmission {
        admitted_at_unix_ns: 1_700_000_000_999_999_999,
        ..admission.clone()
    };
    let replay = admit_compact_batch(&mut connection, &replay_new_timestamp)
        .expect("replay with another timestamp");
    assert_eq!(replay, AdmissionOutcome::Replay { sequence });
    assert_eq!(replay.inserted(), 0);
    assert_eq!(table_counts(&connection), after_first);
    let receipt = receipt_for_request(&connection, "c03-request-replay")
        .expect("re-read receipt")
        .expect("receipt exists");
    assert_eq!(receipt.batch_digest, batch_digest);
    assert_eq!(
        batch_for_sequence(&connection, sequence)
            .expect("re-read batch")
            .expect("batch exists")
            .admitted_at_unix_ns,
        1_700_000_000_000_000_000
    );
    assert_eq!(
        record_receipt(
            &connection,
            &ReceiptRecord {
                request_id: "c03-request-replay".to_owned(),
                source_id: "harness.c03-fixture".to_owned(),
                batch_digest,
                event_count: 1,
            }
        )
        .expect("direct receipt replay"),
        RecordOutcome::Replay
    );
    assert_eq!(table_counts(&connection), after_first);
}

#[test]
fn v2_c03_conflict() {
    let mut connection = v2_connection();
    let digest_a = sha256_digest(b"c03-conflict-batch-a");
    let digest_b = sha256_digest(b"c03-conflict-batch-b");
    let event_digest_a = sha256_digest(b"c03-conflict-event-a");
    let event_digest_b = sha256_digest(b"c03-conflict-event-b");
    let admission = compact_admission(
        "c03-request-a",
        "harness.c03-fixture",
        digest_a,
        1_700_000_000_000_000_100,
        vec![compact_observation(
            "c03-conflict-event",
            0,
            event_digest_a,
            "c03-session",
            1_700_000_000_000_000_100,
        )],
    );
    let first = admit_compact_batch(&mut connection, &admission).expect("admit first batch");
    let sequence = match first {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("first admission must insert"),
    };
    let baseline = table_counts(&connection);
    assert_eq!(baseline, (1, 1, 1, 0));

    // Changed digest under the same request is rejected without partial writes.
    let changed = CompactBatchAdmission {
        batch_digest: digest_b,
        ..admission.clone()
    };
    let error = admit_compact_batch(&mut connection, &changed).expect_err("changed digest");
    assert!(matches!(error, ReceiptError::ReceiptConflict));
    assert_eq!(table_counts(&connection), baseline);
    assert_eq!(
        receipt_for_request(&connection, "c03-request-a")
            .expect("read receipt")
            .expect("receipt exists")
            .batch_digest,
        digest_a
    );
    assert_eq!(
        history_sequence_for_request(&connection, "c03-request-a").expect("read sequence"),
        Some(sequence)
    );

    // Changed source under the same request and digest is also a conflict.
    let changed_source = CompactBatchAdmission {
        source_id: "harness.c03-other".to_owned(),
        ..admission.clone()
    };
    let error = admit_compact_batch(&mut connection, &changed_source).expect_err("changed source");
    assert!(matches!(error, ReceiptError::ReceiptConflict));
    assert_eq!(table_counts(&connection), baseline);

    // Direct receipt insertion applies the same conflict rule.
    let error = record_receipt(
        &connection,
        &ReceiptRecord {
            request_id: "c03-request-a".to_owned(),
            source_id: "harness.c03-fixture".to_owned(),
            batch_digest: digest_b,
            event_count: 1,
        },
    )
    .expect_err("direct changed digest");
    assert!(matches!(error, ReceiptError::ReceiptConflict));
    assert_eq!(table_counts(&connection), baseline);

    // Positive control: a distinct request with a distinct digest commits and
    // receives its own sequence.
    let second = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-b",
            "harness.c03-fixture",
            digest_b,
            1_700_000_000_000_000_200,
            vec![compact_observation(
                "c03-conflict-event-b",
                0,
                event_digest_b,
                "c03-session",
                1_700_000_000_000_000_200,
            )],
        ),
    )
    .expect("admit distinct batch");
    let second_sequence = match second {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("distinct batch must insert"),
    };
    assert_ne!(second_sequence, sequence);
    assert!(second_sequence > sequence);
    let after_second = table_counts(&connection);
    assert_eq!(after_second, (2, 2, 2, 0));

    // Same event key with a changed event digest is rejected and rolled back.
    let error = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-event-conflict",
            "harness.c03-fixture",
            sha256_digest(b"c03-conflict-batch-c"),
            1_700_000_000_000_000_300,
            vec![compact_observation(
                "c03-conflict-event",
                0,
                event_digest_b,
                "c03-session",
                1_700_000_000_000_000_300,
            )],
        ),
    )
    .expect_err("changed event digest");
    assert!(matches!(error, ReceiptError::EventConflict { .. }));
    assert_eq!(table_counts(&connection), after_second);
    assert!(
        receipt_for_request(&connection, "c03-request-event-conflict")
            .expect("lookup rejected request")
            .is_none()
    );
    assert_eq!(
        observation_digest(&connection, "harness.c03-fixture", "c03-conflict-event", 0)
            .expect("read original observation digest"),
        Some(event_digest_a)
    );

    // Retired observations store exact BLOB digests and reject changed digests.
    let retired_digest = sha256_digest(b"c03-retired-event");
    let retired_changed = sha256_digest(b"c03-retired-event-changed");
    assert_eq!(
        record_retired_observation(
            &connection,
            "harness.c03-fixture",
            "c03-retired-event",
            0,
            retired_digest,
        )
        .expect("record retired observation"),
        RecordOutcome::Inserted
    );
    assert_eq!(
        record_retired_observation(
            &connection,
            "harness.c03-fixture",
            "c03-retired-event",
            0,
            retired_digest,
        )
        .expect("replay retired observation"),
        RecordOutcome::Replay
    );
    let error = record_retired_observation(
        &connection,
        "harness.c03-fixture",
        "c03-retired-event",
        0,
        retired_changed,
    )
    .expect_err("changed retired digest");
    assert!(matches!(error, ReceiptError::EventConflict { .. }));
    assert_eq!(
        retired_observation_digest(&connection, "harness.c03-fixture", "c03-retired-event", 0)
            .expect("read retired digest"),
        Some(retired_digest)
    );
    let (retired_type, retired_length): (String, i64) = connection
        .query_row(
            "SELECT typeof(event_digest), length(event_digest)
             FROM agenturm_retired_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = 0",
            ["harness.c03-fixture", "c03-retired-event"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("inspect retired digest storage");
    assert_eq!(retired_type, "blob");
    assert_eq!(retired_length, 32);

    // Admission against a retired observation with a changed digest rolls back.
    let after_retired = table_counts(&connection);
    let error = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-retired-conflict",
            "harness.c03-fixture",
            sha256_digest(b"c03-conflict-batch-d"),
            1_700_000_000_000_000_400,
            vec![compact_observation(
                "c03-retired-event",
                0,
                retired_changed,
                "c03-session",
                1_700_000_000_000_000_400,
            )],
        ),
    )
    .expect_err("changed retired event digest during admission");
    assert!(matches!(error, ReceiptError::EventConflict { .. }));
    assert_eq!(table_counts(&connection), after_retired);
    assert!(
        receipt_for_request(&connection, "c03-request-retired-conflict")
            .expect("lookup rejected retired request")
            .is_none()
    );
    assert_eq!(
        retired_observation_digest(&connection, "harness.c03-fixture", "c03-retired-event", 0)
            .expect("read retired digest after rejection"),
        Some(retired_digest)
    );
}

#[test]
fn v2_c03_legacy() {
    let known = Sha256Digest::from_legacy_hex(SHA256_ABC).expect("valid legacy hex");
    assert_eq!(known.as_bytes(), &decode_hex(SHA256_ABC)[..]);
    assert_eq!(known.to_legacy_hex(), SHA256_ABC);
    assert_eq!(known.to_string(), SHA256_ABC);
    let arbitrary: [u8; 32] = std::array::from_fn(|index| (index as u8).wrapping_mul(7));
    let arbitrary_digest = Sha256Digest::from_bytes(&arbitrary).expect("exact 32 bytes");
    let encoded = arbitrary_digest.to_legacy_hex();
    assert_eq!(encoded.len(), 64);
    assert!(
        encoded
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    assert_eq!(
        Sha256Digest::from_legacy_hex(&encoded).expect("round-trip legacy hex"),
        arbitrary_digest
    );
    assert_eq!(arbitrary_digest.as_slice(), arbitrary.as_slice());
    assert_eq!(Sha256Digest::from_array(arbitrary), arbitrary_digest);

    // Serde uses the canonical 64-character legacy hex representation.
    let json = serde_json::to_string(&known).expect("serialize digest");
    assert_eq!(json, format!("\"{SHA256_ABC}\""));
    let round_tripped: Sha256Digest = serde_json::from_str(&json).expect("deserialize digest");
    assert_eq!(round_tripped, known);
    let malformed_json = format!("\"{}\"", SHA256_ABC.to_ascii_uppercase());
    assert!(serde_json::from_str::<Sha256Digest>(&malformed_json).is_err());

    let malformed = [
        String::new(),
        "a".repeat(63),
        "a".repeat(65),
        SHA256_ABC.to_ascii_uppercase(),
        format!("0x{}", &SHA256_ABC[2..]),
        format!(" {SHA256_ABC}"),
        format!("{SHA256_ABC} "),
        format!("{SHA256_ABC}\n"),
        format!("{}g", &SHA256_ABC[..63]),
        format!("{}g", SHA256_ABC[..63].to_ascii_uppercase()),
    ];
    for input in &malformed {
        let error = Sha256Digest::from_legacy_hex(input).expect_err("malformed legacy hex");
        assert!(matches!(error, ReceiptError::MalformedDigestHex));
        let escaped = serde_json::to_string(input).expect("encode malformed JSON");
        assert!(serde_json::from_str::<Sha256Digest>(&escaped).is_err());
    }
    for length in [0usize, 1, 31, 33, 64] {
        let bytes = vec![0u8; length];
        let error = Sha256Digest::from_bytes(&bytes).expect_err("wrong digest length");
        assert!(matches!(
            error,
            ReceiptError::DigestLength {
                expected: 32,
                actual
            } if actual == length
        ));
    }

    // Typed SQLite mapping stores and reads exact 32-byte BLOBs only.
    let connection = v2_connection();
    let receipt = ReceiptRecord {
        request_id: "c03-legacy-binary".to_owned(),
        source_id: "harness.c03-fixture".to_owned(),
        batch_digest: arbitrary_digest,
        event_count: 0,
    };
    assert_eq!(
        record_receipt(&connection, &receipt).expect("insert typed receipt"),
        RecordOutcome::Inserted
    );
    let stored: Sha256Digest = connection
        .query_row(
            "SELECT batch_digest FROM agenturm_ingest_receipts WHERE request_id = ?1",
            ["c03-legacy-binary"],
            |row| row.get(0),
        )
        .expect("read typed BLOB");
    assert_eq!(stored, arbitrary_digest);
    let round_trip: Vec<u8> = connection
        .query_row("SELECT ?1", [arbitrary_digest], |row| row.get(0))
        .expect("SQLite BLOB round-trip");
    assert_eq!(round_trip, arbitrary.as_slice());

    // Schema constraints reject legacy text, truncated/padded digests and
    // noncanonical encoding in receipts, observations and retired rows.
    for (index, value) in [
        rusqlite::types::Value::Text(SHA256_ABC.to_owned()),
        rusqlite::types::Value::Blob(vec![0u8; 0]),
        rusqlite::types::Value::Blob(vec![0u8; 31]),
        rusqlite::types::Value::Blob(vec![0u8; 33]),
        rusqlite::types::Value::Blob(vec![0u8; 64]),
    ]
    .into_iter()
    .enumerate()
    {
        let error = connection
            .execute(
                "INSERT INTO agenturm_ingest_receipts
                    (request_id, source_id, batch_digest, event_count)
                 VALUES (?1, 'harness.c03-fixture', ?2, 0)",
                params![format!("c03-schema-receipt-{index}"), value],
            )
            .expect_err("schema must reject malformed receipt digest");
        assert!(error.to_string().contains("CHECK constraint failed"));
    }
    for (index, value) in [
        rusqlite::types::Value::Text(SHA256_ABC.to_owned()),
        rusqlite::types::Value::Blob(vec![0u8; 31]),
        rusqlite::types::Value::Blob(vec![0u8; 33]),
    ]
    .into_iter()
    .enumerate()
    {
        let error = connection
            .execute(
                "INSERT INTO agenturm_retired_observations
                    (source_id, event_id, revision, event_digest)
                 VALUES ('harness.c03-fixture', ?1, 0, ?2)",
                params![format!("c03-schema-retired-{index}"), value],
            )
            .expect_err("schema must reject malformed retired digest");
        assert!(error.to_string().contains("CHECK constraint failed"));
    }
    assert_eq!(
        record_retired_observation(
            &connection,
            "harness.c03-fixture",
            "c03-legacy-retired",
            0,
            arbitrary_digest,
        )
        .expect("record typed retired observation"),
        RecordOutcome::Inserted
    );
    let stored_retired: Sha256Digest = connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
             WHERE source_id = 'harness.c03-fixture' AND event_id = 'c03-legacy-retired'
               AND revision = 0",
            [],
            |row| row.get(0),
        )
        .expect("read retired BLOB");
    assert_eq!(stored_retired, arbitrary_digest);

    // Observation digests also reject text/truncated/padded values.
    let mut mutable = connection;
    let admission_observation_digest = sha256_digest(b"c03-legacy-observation");
    admit_compact_batch(
        &mut mutable,
        &compact_admission(
            "c03-legacy-request",
            "harness.c03-fixture",
            sha256_digest(b"c03-legacy-batch"),
            10,
            vec![compact_observation(
                "c03-legacy-observation",
                0,
                admission_observation_digest,
                "c03-session",
                10,
            )],
        ),
    )
    .expect("admit legacy fixture batch");
    for (event_index, value) in [
        rusqlite::types::Value::Text(SHA256_ABC.to_owned()),
        rusqlite::types::Value::Blob(vec![0u8; 31]),
        rusqlite::types::Value::Blob(vec![0u8; 33]),
    ]
    .into_iter()
    .enumerate()
    {
        let error = mutable
            .execute(
                "INSERT INTO agenturm_observations
                    (source_id, event_id, revision, history_sequence, event_digest,
                     scope, session_id, observed_at_unix_ns, kind_json)
                 VALUES ('harness.c03-fixture', ?1, 0, 1, ?2,
                         'session', 'c03-session', 10, '{}')",
                params![format!("c03-bad-observation-{event_index}"), value],
            )
            .expect_err("schema must reject malformed observation digest");
        assert!(error.to_string().contains("CHECK constraint failed"));
    }
    assert_eq!(
        observation_digest(&mutable, "harness.c03-fixture", "c03-legacy-observation", 0)
            .expect("read observation digest"),
        Some(admission_observation_digest)
    );

    // Corrupt rows written by bypassing schema checks fail closed when read,
    // replayed or updated through the typed API.
    let corrupt = Connection::open_in_memory().expect("open corrupt fixture");
    install_schema(&corrupt).expect("install corrupt fixture schema");
    corrupt
        .execute_batch("PRAGMA ignore_check_constraints = ON; PRAGMA foreign_keys = OFF;")
        .expect("enable corrupt fixture writes");
    for (request_id, value) in [
        (
            "c03-corrupt-short",
            rusqlite::types::Value::Blob(vec![0u8; 31]),
        ),
        (
            "c03-corrupt-text",
            rusqlite::types::Value::Text(SHA256_ABC.to_owned()),
        ),
        (
            "c03-corrupt-padded",
            rusqlite::types::Value::Blob(vec![0u8; 33]),
        ),
    ] {
        corrupt
            .execute(
                "INSERT INTO agenturm_ingest_receipts
                    (request_id, source_id, batch_digest, event_count)
                 VALUES (?1, 'harness.c03-fixture', ?2, 0)",
                params![request_id, value],
            )
            .expect("insert corrupt receipt fixture");
        assert!(receipt_for_request(&corrupt, request_id).is_err());
        let error = record_receipt(
            &corrupt,
            &ReceiptRecord {
                request_id: request_id.to_owned(),
                source_id: "harness.c03-fixture".to_owned(),
                batch_digest: known,
                event_count: 0,
            },
        )
        .expect_err("corrupt receipt fails closed on write");
        assert!(matches!(
            error,
            ReceiptError::Sqlite(_) | ReceiptError::MalformedDigestHex
        ));
    }
    corrupt
        .execute(
            "INSERT INTO agenturm_ingest_receipts
                (request_id, source_id, batch_digest, event_count)
             VALUES ('c03-corrupt-count', 'harness.c03-fixture', ?1, -1)",
            [known.as_slice()],
        )
        .expect("insert corrupt negative count");
    assert!(receipt_for_request(&corrupt, "c03-corrupt-count").is_err());

    for (event_id, value) in [
        (
            "c03-corrupt-retired-short",
            rusqlite::types::Value::Blob(vec![0u8; 31]),
        ),
        (
            "c03-corrupt-retired-text",
            rusqlite::types::Value::Text(SHA256_ABC.to_owned()),
        ),
    ] {
        corrupt
            .execute(
                "INSERT INTO agenturm_retired_observations
                    (source_id, event_id, revision, event_digest)
                 VALUES ('harness.c03-fixture', ?1, 0, ?2)",
                params![event_id, value],
            )
            .expect("insert corrupt retired fixture");
        assert!(retired_observation_digest(&corrupt, "harness.c03-fixture", event_id, 0).is_err());
        let error = record_retired_observation(&corrupt, "harness.c03-fixture", event_id, 0, known)
            .expect_err("corrupt retired row fails closed on write");
        assert!(matches!(
            error,
            ReceiptError::Sqlite(_) | ReceiptError::MalformedDigestHex
        ));
    }

    corrupt
        .execute(
            "INSERT INTO agenturm_history_batches(sequence, request_id, admitted_at_unix_ns)
             VALUES (1, 'c03-corrupt-request', 0)",
            [],
        )
        .expect("insert corrupt subject history batch");
    corrupt
        .execute(
            "INSERT INTO agenturm_observations
                (source_id, event_id, revision, history_sequence, event_digest,
                 scope, session_id, observed_at_unix_ns, kind_json)
             VALUES ('harness.c03-fixture', 'c03-corrupt-observation', 0, 1, X'0001',
                     'session', 'c03-session', 0, '{}')",
            [],
        )
        .expect("insert corrupt observation fixture");
    assert!(
        observation_digest(
            &corrupt,
            "harness.c03-fixture",
            "c03-corrupt-observation",
            0
        )
        .is_err()
    );
}

#[test]
fn v2_c03_sequence() {
    let mut connection = v2_connection();
    let shared_timestamp: i64 = 1_700_000_000_555_555_555;
    let first = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-same-time-a",
            "harness.c03-fixture",
            sha256_digest(b"c03-sequence-a"),
            shared_timestamp,
            vec![compact_observation(
                "c03-event-same-time-a",
                0,
                sha256_digest(b"c03-sequence-event-a"),
                "c03-session",
                shared_timestamp,
            )],
        ),
    )
    .expect("admit first same-time batch");
    let first_sequence = match first {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("first batch must commit"),
    };
    let second = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-same-time-b",
            "harness.c03-fixture",
            sha256_digest(b"c03-sequence-b"),
            shared_timestamp,
            vec![compact_observation(
                "c03-event-same-time-b",
                0,
                sha256_digest(b"c03-sequence-event-b"),
                "c03-session",
                shared_timestamp,
            )],
        ),
    )
    .expect("admit second same-time batch");
    let second_sequence = match second {
        AdmissionOutcome::Committed { sequence, inserted } => {
            assert_eq!(inserted, 1);
            sequence
        }
        AdmissionOutcome::Replay { .. } => panic!("second batch must commit"),
    };
    assert!(first_sequence.get() >= 1);
    assert!(second_sequence.get() >= 1);
    assert_ne!(first_sequence, second_sequence);
    assert!(second_sequence > first_sequence);

    let (batch_count, timestamp_count, sequence_count): (i64, i64, i64) = connection
        .query_row(
            "SELECT COUNT(*), COUNT(DISTINCT admitted_at_unix_ns), COUNT(DISTINCT sequence)
             FROM agenturm_history_batches",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("inspect history batch uniqueness");
    assert_eq!(batch_count, 2);
    assert_eq!(timestamp_count, 1);
    assert_eq!(sequence_count, 2);
    assert_eq!(table_counts(&connection), (2, 2, 2, 0));

    for (sequence, request_id) in [
        (first_sequence, "c03-request-same-time-a"),
        (second_sequence, "c03-request-same-time-b"),
    ] {
        let batch: BatchRecord = batch_for_sequence(&connection, sequence)
            .expect("lookup batch by sequence")
            .expect("batch exists");
        assert_eq!(batch.sequence, sequence);
        assert_eq!(batch.request_id, request_id);
        assert_eq!(batch.admitted_at_unix_ns, shared_timestamp);
        assert_eq!(
            batch_for_request(&connection, request_id)
                .expect("lookup batch by request")
                .expect("batch exists"),
            batch
        );
        assert_eq!(
            request_id_for_sequence(&connection, sequence).expect("lookup request"),
            Some(request_id.to_owned())
        );
        assert_eq!(
            history_sequence_for_request(&connection, request_id).expect("lookup sequence"),
            Some(sequence)
        );
    }

    assert_eq!(
        observation_reference(
            &connection,
            "harness.c03-fixture",
            "c03-event-same-time-a",
            0
        )
        .expect("lookup first observation"),
        Some(ObservationReference {
            history_sequence: first_sequence,
            request_id: "c03-request-same-time-a".to_owned(),
        })
    );
    assert_eq!(
        observation_reference(
            &connection,
            "harness.c03-fixture",
            "c03-event-same-time-b",
            0
        )
        .expect("lookup second observation"),
        Some(ObservationReference {
            history_sequence: second_sequence,
            request_id: "c03-request-same-time-b".to_owned(),
        })
    );
    let joined_request: String = connection
        .query_row(
            "SELECT batch.request_id
             FROM agenturm_observations AS observation
             JOIN agenturm_history_batches AS batch
               ON batch.sequence = observation.history_sequence
             WHERE observation.event_id = 'c03-event-same-time-a'",
            [],
            |row| row.get(0),
        )
        .expect("join observation to exact request identity");
    assert_eq!(joined_request, "c03-request-same-time-a");

    // Replaying either batch reuses its exact sequence and allocates nothing.
    let replayed_first = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-same-time-a",
            "harness.c03-fixture",
            sha256_digest(b"c03-sequence-a"),
            shared_timestamp + 1,
            vec![compact_observation(
                "c03-event-same-time-a",
                0,
                sha256_digest(b"c03-sequence-event-a"),
                "c03-session",
                shared_timestamp,
            )],
        ),
    )
    .expect("replay first batch");
    assert_eq!(
        replayed_first,
        AdmissionOutcome::Replay {
            sequence: first_sequence
        }
    );
    assert_eq!(replayed_first.inserted(), 0);
    assert_eq!(table_counts(&connection), (2, 2, 2, 0));

    let error = admit_compact_batch(
        &mut connection,
        &compact_admission(
            "c03-request-same-time-a",
            "harness.c03-fixture",
            sha256_digest(b"c03-sequence-conflict"),
            shared_timestamp,
            vec![compact_observation(
                "c03-event-same-time-a",
                0,
                sha256_digest(b"c03-sequence-event-a"),
                "c03-session",
                shared_timestamp,
            )],
        ),
    )
    .expect_err("conflicting digest must not allocate a new sequence");
    assert!(matches!(error, ReceiptError::ReceiptConflict));
    assert_eq!(table_counts(&connection), (2, 2, 2, 0));

    // Duplicate history batch allocation and orphan references fail closed.
    let error = record_history_batch(&connection, "c03-request-same-time-a", shared_timestamp)
        .expect_err("duplicate history batch");
    assert!(matches!(error, ReceiptError::DuplicateHistoryBatch { .. }));
    let error = record_history_batch(&connection, "c03-request-missing", shared_timestamp)
        .expect_err("history batch without receipt");
    assert!(matches!(error, ReceiptError::MissingReceipt { .. }));
    assert_eq!(table_counts(&connection), (2, 2, 2, 0));
    let error = connection
        .execute(
            "INSERT INTO agenturm_observations
                (source_id, event_id, revision, history_sequence, event_digest,
                 scope, session_id, observed_at_unix_ns, kind_json)
             VALUES ('harness.c03-fixture', 'c03-orphan-event', 0, 999999, ?1,
                     'session', 'c03-session', 0, '{}')",
            [Sha256Digest::from_bytes(&[1u8; 32])
                .expect("digest")
                .as_slice()],
        )
        .expect_err("orphan sequence reference must fail foreign key check");
    assert!(error.to_string().contains("FOREIGN KEY"));
    assert!(HistorySequence::new(0).is_err());
    assert!(HistorySequence::new(-1).is_err());
    assert_eq!(HistorySequence::new(1).expect("positive sequence").get(), 1);

    // Caller-allocated global watermark sequences stay unique per batch.
    let explicit = v2_connection();
    for request_id in ["c03-explicit-a", "c03-explicit-b"] {
        record_receipt(
            &explicit,
            &ReceiptRecord::new(
                request_id,
                "harness.c03-fixture",
                sha256_digest(request_id.as_bytes()),
                0,
            )
            .expect("valid receipt"),
        )
        .expect("record explicit receipt");
    }
    let explicit_sequence = HistorySequence::new(41).expect("positive explicit sequence");
    assert_eq!(
        record_history_batch_with_sequence(
            &explicit,
            "c03-explicit-a",
            explicit_sequence,
            shared_timestamp,
        )
        .expect("record explicit sequence"),
        explicit_sequence
    );
    assert_eq!(
        batch_for_sequence(&explicit, explicit_sequence)
            .expect("lookup explicit batch")
            .expect("explicit batch exists")
            .request_id,
        "c03-explicit-a"
    );
    let duplicate_sequence = record_history_batch_with_sequence(
        &explicit,
        "c03-explicit-b",
        explicit_sequence,
        shared_timestamp,
    )
    .expect_err("duplicate explicit sequence must fail");
    assert!(matches!(
        duplicate_sequence,
        ReceiptError::DuplicateHistorySequence(41)
    ));
    assert!(
        batch_for_request(&explicit, "c03-explicit-b")
            .expect("lookup rejected explicit batch")
            .is_none()
    );
}
