use super::*;
use crate::TelemetryPayload;
use crate::{CommitOutcome, CompactStore};
use agenturm_kernel::telemetry_summary::{OtlpActivityLog, OtlpErrorLog};
use agenturm_kernel::{TraceSpan, TraceStatus};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

const SOURCE: &str = "otlp.compact-test";
const TARGET: &str = "harness.codex.selected";
const TRACE_ID: &str = "1234567890abcdef1234567890abcdef";
const SPAN_ID: &str = "1234567890abcdef";
const SPAN_TEXT: &str = "private compact span text";
const LOG_TEXT: &str = "private compact error log";

fn connection() -> Connection {
    let connection = Connection::open_in_memory().expect("open compact in-memory fixture");
    create_schema(&connection).expect("create compact admission schema");
    validate_schema(&connection).expect("validate compact admission schema");
    connection
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct CompactFileFixture {
    root: PathBuf,
    database: PathBuf,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl CompactFileFixture {
    fn new() -> Self {
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);

        loop {
            let root = std::env::temp_dir().join(format!(
                "agenturm-compact-telemetry-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => {
                    return Self {
                        database: root.join("history.sqlite"),
                        root,
                    };
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create compact telemetry test directory: {error}"),
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for CompactFileFixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).expect("remove compact telemetry test directory");
    }
}

fn telemetry_binding(target: Option<&str>) -> TelemetryBinding {
    TelemetryBinding {
        source_id: ExtensionId::parse(SOURCE).expect("valid telemetry source"),
        native_source_id: target
            .map(|value| ExtensionId::parse(value).expect("valid native target")),
    }
}

fn span(span_id: &str, observed_at: u64, target: Option<&str>) -> StoredObservation {
    StoredObservation {
        event_id: format!("otlp:{TRACE_ID}:{span_id}"),
        revision: 0,
        identity: super::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-compact".to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: observed_at,
        kind: ObservationKind::TraceSpan(TraceSpan {
            trace_id: TRACE_ID.to_owned(),
            span_id: span_id.to_owned(),
            parent_span_id: None,
            target_source_id: target.map(str::to_owned),
            target_operation_id: None,
            started_at_unix_ns: 1,
            status: TraceStatus::Ok,
        }),
    }
}

fn payload(event_id: &str, input: &str, output: Option<&str>) -> TelemetryPayloadRecord {
    TelemetryPayloadRecord {
        event_id: event_id.to_owned(),
        payload: TelemetryPayload {
            input: Some(input.to_owned()),
            output: output.map(str::to_owned),
        },
    }
}

fn make_batch(
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        SOURCE,
        expected_cursor.map(str::to_owned),
        next_cursor,
        observations,
    )
    .expect("construct deterministic observation batch")
}

fn receipt_counts(connection: &Connection) -> (i64, i64, i64, i64, Option<String>) {
    (
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_ingest_receipts", [], |row| {
                row.get(0)
            })
            .unwrap(),
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_history_batches", [], |row| {
                row.get(0)
            })
            .unwrap(),
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
                row.get(0)
            })
            .unwrap(),
        connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_telemetry_payloads",
                [],
                |row| row.get(0),
            )
            .unwrap(),
        compact_source_cursor(connection, SOURCE).unwrap(),
    )
}

#[test]
fn compact_span_payload_uses_compact_keys_and_rejects_bad_bindings_atomically() {
    let mut connection = connection();
    let binding = telemetry_binding(Some(TARGET));
    let observation = span(SPAN_ID, 10, Some(TARGET));
    let event_id = observation.event_id.clone();
    let first_batch = make_batch(None, "cursor-span-1", vec![observation.clone()]);
    let record = payload(&event_id, SPAN_TEXT, None);

    assert_eq!(
        admit_compact_collection_batch(
            &mut connection,
            &first_batch,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&record)
            )),
            false,
        )
        .unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );

    let (source_key, payload_sequence, observation_sequence, digest, body): (
        i64,
        i64,
        i64,
        Vec<u8>,
        Option<String>,
    ) = connection
        .query_row(
            "SELECT payload.source_key, payload.history_sequence,
                    observation.history_sequence, payload.payload_digest,
                    payload.payload_json
             FROM agenturm_telemetry_payloads AS payload
             JOIN agenturm_observations AS observation
               ON observation.source_key = payload.source_key
              AND observation.event_id = payload.event_id
              AND observation.revision = payload.revision
              AND observation.history_sequence = payload.history_sequence
             WHERE payload.event_id = ?1",
            [&event_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .expect("read compact payload mapping");
    assert!(source_key > 0);
    assert_eq!(payload_sequence, observation_sequence);
    assert_eq!(
        body,
        Some(r#"{"input":"private compact span text"}"#.to_owned())
    );
    assert_eq!(
        digest,
        Sha256::digest(
            [
                b"agenturm-telemetry-payload/1\0".as_slice(),
                body.as_deref().unwrap().as_bytes(),
            ]
            .concat()
        )
        .to_vec()
    );
    let columns = {
        let mut statement = connection
            .prepare("PRAGMA table_info(agenturm_telemetry_payloads)")
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(
        columns,
        [
            "source_key",
            "event_id",
            "revision",
            "history_sequence",
            "payload_digest",
            "payload_json"
        ]
    );

    let rejected_binding = telemetry_binding(Some("otlp.not-a-native-source"));
    let rejected_batch = make_batch(
        Some("cursor-span-1"),
        "cursor-span-2",
        vec![span("abcdef1234567890", 11, Some(TARGET))],
    );
    let wrong_binding_record = payload(&rejected_batch.observations[0].event_id, SPAN_TEXT, None);
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &rejected_batch,
            Some(CompactTelemetryAdmission::Spans(
                &rejected_binding,
                std::slice::from_ref(&wrong_binding_record)
            )),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));

    let wrong_event = payload(
        "otlp:abcdef1234567890abcdef1234567890:0123456789abcdef",
        SPAN_TEXT,
        None,
    );
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &rejected_batch,
            Some(CompactTelemetryAdmission::Spans(
                &telemetry_binding(Some(TARGET)),
                std::slice::from_ref(&wrong_event)
            )),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));
    for rejected in [
        payload(&rejected_batch.observations[0].event_id, "", None),
        payload(
            &rejected_batch.observations[0].event_id,
            &"x".repeat(MAX_TELEMETRY_PAYLOAD_TEXT_BYTES + 1),
            None,
        ),
        payload(
            &rejected_batch.observations[0].event_id,
            "Authorization: Bearer secret",
            None,
        ),
    ] {
        assert!(matches!(
            admit_compact_collection_batch(
                &mut connection,
                &rejected_batch,
                Some(CompactTelemetryAdmission::Spans(
                    &telemetry_binding(Some(TARGET)),
                    std::slice::from_ref(&rejected)
                )),
                false,
            ),
            Err(AdmissionError::Invalid(_))
        ));
    }
    let duplicate_record = payload(&rejected_batch.observations[0].event_id, SPAN_TEXT, None);
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &rejected_batch,
            Some(CompactTelemetryAdmission::Spans(
                &telemetry_binding(Some(TARGET)),
                &[duplicate_record.clone(), duplicate_record]
            )),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));
    let mut operation_span = rejected_batch.observations[0].clone();
    operation_span.identity.operation_id = Some("operation-1".to_owned());
    let operation_batch = make_batch(
        Some("cursor-span-1"),
        "cursor-span-operation",
        vec![operation_span],
    );
    let operation_payload = payload(&operation_batch.observations[0].event_id, SPAN_TEXT, None);
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &operation_batch,
            Some(CompactTelemetryAdmission::Spans(
                &telemetry_binding(Some(TARGET)),
                std::slice::from_ref(&operation_payload)
            )),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));
    assert_eq!(
        receipt_counts(&connection),
        (1, 1, 1, 1, Some("cursor-span-1".into()))
    );
}

#[test]
fn compact_log_payload_is_scalar_error_only_and_preserves_redaction_bounds() {
    let mut connection = connection();
    let binding = telemetry_binding(Some(TARGET));
    let log_event = format!("otlp-error-log:{}", "a".repeat(64));
    let error = StoredObservation {
        event_id: log_event.clone(),
        revision: 0,
        identity: super::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-log".to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 20,
        kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
            severity_number: 17,
            source_time_unix_ns: Some(20),
            observed_time_unix_ns: None,
            trace_id: None,
            span_id: None,
            target_source_id: Some(TARGET.to_owned()),
        }),
    };
    let activity_event = format!("otlp-log:{}", "b".repeat(64));
    let activity = StoredObservation {
        event_id: activity_event.clone(),
        revision: 0,
        identity: super::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-log".to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 21,
        kind: ObservationKind::OtlpActivityLog(OtlpActivityLog {
            reported_error: true,
            target_source_id: Some(TARGET.to_owned()),
            usage: None,
            cost: None,
        }),
    };
    let first = make_batch(None, "cursor-log-1", vec![error, activity]);
    let log_binding = TelemetryLogTextBinding::from(&binding);
    let record = payload(&log_event, LOG_TEXT, None);
    assert_eq!(
        admit_compact_collection_batch(
            &mut connection,
            &first,
            Some(CompactTelemetryAdmission::Logs(
                &log_binding,
                std::slice::from_ref(&record)
            )),
            false,
        )
        .unwrap(),
        CommitOutcome::Committed { inserted: 2 }
    );

    for rejected in [
        payload(&activity_event, LOG_TEXT, None),
        payload(&log_event, LOG_TEXT, Some("must-not-have-output")),
        payload(&log_event, "Authorization: Bearer secret", None),
        payload(&log_event, "", None),
        payload(
            &log_event,
            &"x".repeat(MAX_TELEMETRY_PAYLOAD_TEXT_BYTES + 1),
            None,
        ),
        payload(
            &format!("otlp-error-log:{}", "A".repeat(64)),
            LOG_TEXT,
            None,
        ),
    ] {
        assert!(matches!(
            admit_compact_collection_batch(
                &mut connection,
                &first,
                Some(CompactTelemetryAdmission::Logs(
                    &log_binding,
                    std::slice::from_ref(&rejected)
                )),
                false,
            ),
            Err(AdmissionError::Invalid(_))
        ));
    }
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &first,
            Some(CompactTelemetryAdmission::Logs(
                &log_binding,
                &[record.clone(), record.clone()]
            )),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));

    let many_logs = (0..33)
        .map(|index| {
            let event_id = format!("otlp-error-log:{index:064x}");
            StoredObservation {
                event_id,
                revision: 0,
                identity: super::ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-many-logs".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: index + 100,
                kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
                    severity_number: 17,
                    source_time_unix_ns: Some(index + 100),
                    observed_time_unix_ns: None,
                    trace_id: None,
                    span_id: None,
                    target_source_id: Some(TARGET.to_owned()),
                }),
            }
        })
        .collect::<Vec<_>>();
    let many_batch = make_batch(None, "cursor-log-many", many_logs.clone());
    let many_records = many_logs
        .iter()
        .map(|row| {
            payload(
                &row.event_id,
                &"x".repeat(MAX_TELEMETRY_PAYLOAD_TEXT_BYTES),
                None,
            )
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &many_batch,
            Some(CompactTelemetryAdmission::Logs(&log_binding, &many_records)),
            false,
        ),
        Err(AdmissionError::Invalid(_))
    ));
    assert_eq!(
        receipt_counts(&connection),
        (1, 1, 2, 1, Some("cursor-log-1".into()))
    );
}

#[test]
fn compact_telemetry_replay_is_immutable_and_push_duplicates_do_not_advance_cursor() {
    let mut connection = connection();
    let binding = telemetry_binding(None);
    let observation = span(SPAN_ID, 30, None);
    let event_id = observation.event_id.clone();
    let first = make_batch(None, "cursor-newest", vec![observation.clone()]);
    let record = payload(&event_id, SPAN_TEXT, None);
    let telemetry = Some(CompactTelemetryAdmission::Spans(
        &binding,
        std::slice::from_ref(&record),
    ));

    assert_eq!(
        admit_compact_collection_batch(&mut connection, &first, telemetry, false).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let after_first = receipt_counts(&connection);
    assert_eq!(
        admit_compact_collection_batch(&mut connection, &first, telemetry, true).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(receipt_counts(&connection), after_first);

    let changed = payload(&event_id, "different text", None);
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &first,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&changed)
            )),
            false,
        ),
        Err(AdmissionError::RequestConflict)
    ));

    let older_push = make_batch(
        Some("cursor-newest"),
        "cursor-older",
        vec![observation.clone()],
    );
    assert_eq!(
        admit_compact_collection_batch(&mut connection, &older_push, telemetry, true).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(receipt_counts(&connection), after_first);

    let same_cursor = make_batch(Some("cursor-newest"), "cursor-newest", vec![observation]);
    assert_eq!(
        admit_compact_collection_batch(&mut connection, &same_cursor, telemetry, false).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(receipt_counts(&connection), after_first);

    let without_payload = span("abcdef1234567890", 31, None);
    let no_payload_batch = make_batch(
        Some("cursor-newest"),
        "cursor-no-payload",
        vec![without_payload.clone()],
    );
    assert_eq!(
        admit_compact_collection_batch(&mut connection, &no_payload_batch, None, false).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let after_no_payload = receipt_counts(&connection);
    let attempted_attachment = payload(&without_payload.event_id, SPAN_TEXT, None);
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &no_payload_batch,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&attempted_attachment)
            )),
            false,
        ),
        Err(AdmissionError::RequestConflict)
    ));
    assert_eq!(receipt_counts(&connection), after_no_payload);
}

#[test]
fn compact_telemetry_failure_rolls_back_payload_receipt_history_and_cursor() {
    let mut connection = connection();
    let binding = telemetry_binding(None);
    let observation = span(SPAN_ID, 40, None);
    let record = payload(&observation.event_id, SPAN_TEXT, None);
    let rollback_batch = make_batch(None, "cursor-rollback", vec![observation]);
    let _fault = test_faults::with_faults(test_faults::FaultAction::Fail, Default::default());

    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &rollback_batch,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&record)
            )),
            false,
        ),
        Err(AdmissionError::InjectedFailure)
    ));
    assert_eq!(receipt_counts(&connection), (0, 0, 0, 0, None));
}

#[test]
fn compact_retention_purge_drops_text_but_preserves_digest_on_replay() {
    let mut connection = connection();
    let binding = telemetry_binding(None);
    let observation = span(SPAN_ID, 10, None);
    let event_id = observation.event_id.clone();
    let first = make_batch(None, "cursor-expired", vec![observation.clone()]);
    let record = payload(&event_id, SPAN_TEXT, None);
    let telemetry = Some(CompactTelemetryAdmission::Spans(
        &binding,
        std::slice::from_ref(&record),
    ));

    assert_eq!(
        admit_compact_collection_batch(&mut connection, &first, telemetry, false).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let (digest_before_expiry, json_before_expiry): (Vec<u8>, Option<String>) = connection
        .query_row(
            "SELECT payload_digest, payload_json FROM agenturm_telemetry_payloads
             WHERE event_id = ?1",
            [&event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(digest_before_expiry.len(), 32);
    assert!(json_before_expiry.is_some());

    let counts = receipt_counts(&connection);
    connection
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 100 WHERE singleton = 1",
            [],
        )
        .unwrap();
    assert_eq!(
        admit_compact_collection_batch(&mut connection, &first, telemetry, false).unwrap(),
        CommitOutcome::Replay
    );
    let (digest_after_exact_replay, json_after_exact_replay): (Vec<u8>, Option<String>) =
        connection
            .query_row(
                "SELECT payload_digest, payload_json FROM agenturm_telemetry_payloads
                 WHERE event_id = ?1",
                [&event_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
    assert_eq!(digest_after_exact_replay, digest_before_expiry);
    assert_eq!(json_after_exact_replay, None);
    assert_eq!(receipt_counts(&connection), counts);

    let retry = make_batch(
        Some("cursor-expired"),
        "cursor-expired-old-export",
        vec![observation],
    );
    assert_eq!(
        admit_compact_collection_batch(
            &mut connection,
            &retry,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&record)
            )),
            true,
        )
        .unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(receipt_counts(&connection), counts);
    let (digest_after_expiry, retained_json): (Vec<u8>, Option<String>) = connection
        .query_row(
            "SELECT payload_digest, payload_json FROM agenturm_telemetry_payloads
             WHERE event_id = ?1",
            [&event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(digest_after_expiry, digest_before_expiry);
    assert_eq!(retained_json, None);

    let changed = payload(&event_id, "replacement text", None);
    let conflict = make_batch(
        Some("cursor-expired"),
        "cursor-expired-next",
        vec![span(SPAN_ID, 10, None)],
    );
    assert!(matches!(
        admit_compact_collection_batch(
            &mut connection,
            &conflict,
            Some(CompactTelemetryAdmission::Spans(
                &binding,
                std::slice::from_ref(&changed)
            )),
            false,
        ),
        Err(AdmissionError::RequestConflict)
    ));
    assert_eq!(
        connection
            .query_row(
                "SELECT payload_json FROM agenturm_telemetry_payloads WHERE event_id = ?1",
                [&event_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap(),
        None
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_file_handle_admits_span_log_and_push_exports() {
    let fixture = CompactFileFixture::new();
    let mut store =
        CompactStore::create_fresh(&fixture.database).expect("create file-backed CompactStore");
    let supported = CompactStore::supported_capabilities();
    assert!(supported.contains(&crate::CompactCapability::TelemetryAdmission));
    assert!(supported.contains(&crate::CompactCapability::PushExport));
    assert!(!supported.contains(&crate::CompactCapability::TelemetryPayloads));

    let binding = telemetry_binding(Some(TARGET));
    let observation = span(SPAN_ID, 10, Some(TARGET));
    let event_id = observation.event_id.clone();
    let span_batch = make_batch(None, "cursor-compact-span", vec![observation.clone()]);
    let span_record = payload(&event_id, SPAN_TEXT, None);
    assert_eq!(
        store
            .commit_telemetry_batch(&span_batch, &binding, std::slice::from_ref(&span_record),)
            .unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );

    let log_event = format!("otlp-error-log:{}", "c".repeat(64));
    let error = StoredObservation {
        event_id: log_event.clone(),
        revision: 0,
        identity: super::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-file-log".to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 20,
        kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
            severity_number: 17,
            source_time_unix_ns: Some(20),
            observed_time_unix_ns: None,
            trace_id: None,
            span_id: None,
            target_source_id: Some(TARGET.to_owned()),
        }),
    };
    let activity = StoredObservation {
        event_id: format!("otlp-log:{}", "d".repeat(64)),
        revision: 0,
        identity: super::ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some("session-file-log".to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: 21,
        kind: ObservationKind::OtlpActivityLog(OtlpActivityLog {
            reported_error: true,
            target_source_id: Some(TARGET.to_owned()),
            usage: None,
            cost: None,
        }),
    };
    let log_batch = make_batch(
        Some("cursor-compact-span"),
        "cursor-compact-log",
        vec![error, activity],
    );
    let log_binding = TelemetryLogTextBinding::from(&binding);
    let log_record = payload(&log_event, LOG_TEXT, None);
    assert_eq!(
        store
            .commit_telemetry_log_batch(
                &log_batch,
                &log_binding,
                std::slice::from_ref(&log_record),
            )
            .unwrap(),
        CommitOutcome::Committed { inserted: 2 }
    );

    let push_observation = span("fedcba0987654321", 30, None);
    let push_batch = make_batch(
        Some("cursor-compact-log"),
        "cursor-compact-push",
        vec![push_observation],
    );
    assert_eq!(
        store.commit_push_export(&push_batch).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let cursor_after_push = store.source_cursor(SOURCE).unwrap();
    assert_eq!(cursor_after_push.as_deref(), Some("cursor-compact-push"));
    assert_eq!(
        store.commit_push_export(&push_batch).unwrap(),
        CommitOutcome::Replay
    );

    let older_push = make_batch(
        Some("cursor-compact-push"),
        "cursor-compact-log",
        vec![observation],
    );
    assert_eq!(
        store.commit_push_export(&older_push).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(store.source_cursor(SOURCE).unwrap(), cursor_after_push);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compact_store_file_handle_fails_closed_when_database_mode_is_not_private() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = CompactFileFixture::new();
    let mut store =
        CompactStore::create_fresh(&fixture.database).expect("create file-backed CompactStore");
    let mut permissions = std::fs::metadata(&fixture.database)
        .expect("stat compact database")
        .permissions();
    permissions.set_mode(0o640);
    std::fs::set_permissions(&fixture.database, permissions).expect("weaken test DB mode");

    let observation = span(SPAN_ID, 50, None);
    let event_id = observation.event_id.clone();
    let batch = make_batch(None, "cursor-private-fail", vec![observation]);
    let binding = telemetry_binding(None);
    let record = payload(&event_id, SPAN_TEXT, None);
    assert!(matches!(
        store.commit_telemetry_batch(&batch, &binding, std::slice::from_ref(&record)),
        Err(crate::StoreError::Invalid(
            "telemetry payloads require a private leased compact history"
        ))
    ));
    assert_eq!(store.source_cursor(SOURCE).unwrap(), None);

    let mut database_permissions = std::fs::metadata(&fixture.database)
        .expect("stat compact database again")
        .permissions();
    database_permissions.set_mode(0o600);
    std::fs::set_permissions(&fixture.database, database_permissions)
        .expect("restore compact database mode");
    let lease = agenturm_storage_lease::WriterLease::acquire(&fixture.database)
        .expect("reopen the active compact writer lease");
    let lock_path = lease.lock_path().to_path_buf();
    let mut lock_permissions = std::fs::metadata(&lock_path)
        .expect("stat compact writer lock")
        .permissions();
    lock_permissions.set_mode(0o640);
    std::fs::set_permissions(&lock_path, lock_permissions).expect("weaken test lock mode");
    assert!(matches!(
        store.commit_telemetry_batch(&batch, &binding, std::slice::from_ref(&record)),
        Err(crate::StoreError::CompactStore(_))
    ));
    assert_eq!(store.source_cursor(SOURCE).unwrap(), None);
    let mut lock_permissions = std::fs::metadata(&lock_path)
        .expect("stat compact writer lock after rejection")
        .permissions();
    lock_permissions.set_mode(0o600);
    std::fs::set_permissions(&lock_path, lock_permissions).expect("restore compact lock mode");
}

#[test]
fn compact_log_batch_accepts_the_exact_64_kibibyte_bound() {
    let mut connection = connection();
    let log_binding = TelemetryLogTextBinding::from(&telemetry_binding(Some(TARGET)));
    let logs = (0..32)
        .map(|index| {
            let event_id = format!("otlp-error-log:{index:064x}");
            StoredObservation {
                event_id,
                revision: 0,
                identity: super::ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session-boundary".to_owned()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: index + 200,
                kind: ObservationKind::OtlpErrorLog(OtlpErrorLog {
                    severity_number: 17,
                    source_time_unix_ns: Some(index + 200),
                    observed_time_unix_ns: None,
                    trace_id: None,
                    span_id: None,
                    target_source_id: Some(TARGET.to_owned()),
                }),
            }
        })
        .collect::<Vec<_>>();
    let records = logs
        .iter()
        .map(|row| {
            payload(
                &row.event_id,
                &"x".repeat(MAX_TELEMETRY_PAYLOAD_TEXT_BYTES),
                None,
            )
        })
        .collect::<Vec<_>>();
    let batch = make_batch(None, "cursor-log-64k", logs);

    assert_eq!(
        admit_compact_collection_batch(
            &mut connection,
            &batch,
            Some(CompactTelemetryAdmission::Logs(&log_binding, &records)),
            false,
        )
        .unwrap(),
        CommitOutcome::Committed { inserted: 32 }
    );
    assert_eq!(receipt_counts(&connection).3, 32);
}
