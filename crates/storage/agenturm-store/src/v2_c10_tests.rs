//! Synthetic end-to-end entrypoint and initialization controls for C10.

use super::{
    CandidateError, InitializationStage, SYNTHETIC_CANDIDATE_SCHEMA_VERSION,
    SyntheticCandidateFixture,
};
use crate::v2_admission;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    ObservationBatch, ObservationIdentity, ObservationKind, SessionQuery, StoredObservation,
    StoredScope,
};
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{ObservationQuery, ReadSnapshot};
use rusqlite::params;

const DAY_NS: u64 = 86_400_000_000_000;
const SOURCE: &str = "fixture.c10-source";
const SESSION: &str = "session-c10";

fn observation(event_id: &str, observed_at: u64, kind: ObservationKind) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(SESSION.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns: observed_at,
        kind,
    }
}

fn usage(input_tokens: u64) -> ObservationKind {
    ObservationKind::Usage {
        input_tokens: Some(input_tokens),
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        total_tokens: Some(input_tokens),
    }
}

fn batch(
    request_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch {
        request_id: request_id.to_owned(),
        source_id: SOURCE.to_owned(),
        expected_cursor: expected_cursor.map(str::to_owned),
        next_cursor: next_cursor.to_owned(),
        observations,
    }
}

fn committed_sequence(outcome: AdmissionOutcome) -> i64 {
    match outcome {
        AdmissionOutcome::Committed { sequence, .. } => sequence.get(),
        AdmissionOutcome::Replay { sequence } => {
            panic!(
                "new synthetic request unexpectedly replayed at {}",
                sequence.get()
            )
        }
    }
}

fn usage_query(snapshot_id: Option<ReadSnapshot>, end_unix_ns: u64) -> UsageHistoryQuery {
    UsageHistoryQuery {
        source_id: None,
        session_id: None,
        snapshot_id,
        end_unix_ns,
    }
}

#[test]
fn c10_entrypoint_composes_c05_admission_and_c07_c09_snapshot_reads() {
    let mut fixture = SyntheticCandidateFixture::create().expect("create synthetic candidate");
    let identity = fixture
        .history_identity()
        .expect("candidate history identity");
    assert_eq!(identity.len(), 32);
    assert!(
        identity
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );

    // The final day is within the bounded seven-day C09 usage window.
    let end = 7 * DAY_NS + 100;
    let first_time = end - 20;
    let first = batch(
        "c10-first-request",
        None,
        "c10-cursor-1",
        vec![
            observation(
                "c10-activity",
                first_time,
                ObservationKind::Activity {
                    category: "synthetic".to_owned(),
                },
            ),
            observation("c10-usage-1", first_time, usage(3)),
        ],
    );
    assert_eq!(committed_sequence(fixture.admit_batch(&first).unwrap()), 1);

    let initial_history = fixture
        .query_observations(&ObservationQuery::latest(10))
        .expect("C07 current compact history");
    assert_eq!(initial_history.observations.len(), 2);
    let initial_snapshot = initial_history.snapshot_id;

    let initial_sessions = fixture
        .query_sessions(&SessionQuery::latest(10))
        .expect("C08 current compact roster");
    assert_eq!(initial_sessions.snapshot_id, initial_snapshot);
    assert_eq!(initial_sessions.sessions.len(), 1);
    assert_eq!(
        initial_sessions.sessions[0].session_id, SESSION,
        "C08 returns the session admitted through C05",
    );
    assert_eq!(initial_sessions.sessions[0].observed_at_unix_ns, first_time);

    let initial_usage = fixture
        .query_usage_history(&usage_query(None, end), None)
        .expect("C09 current compact usage projection");
    assert_eq!(initial_usage.snapshot_id, initial_snapshot);
    assert_eq!(initial_usage.days[6].native.reports, 1);
    assert_eq!(
        initial_usage.days[6].native.input_tokens.as_deref(),
        Some("3")
    );

    let second_time = end - 10;
    let second = batch(
        "c10-second-request",
        Some("c10-cursor-1"),
        "c10-cursor-2",
        vec![observation("c10-usage-2", second_time, usage(7))],
    );
    assert_eq!(committed_sequence(fixture.admit_batch(&second).unwrap()), 2);
    assert_eq!(
        fixture.history_identity().expect("stable history identity"),
        identity,
        "admission must not replace the history identity bound to snapshots",
    );

    let pinned_history = fixture
        .query_observations(&ObservationQuery {
            snapshot_id: Some(initial_snapshot),
            ..ObservationQuery::latest(10)
        })
        .expect("C07 historical compact page");
    assert_eq!(pinned_history.snapshot_id, initial_snapshot);
    assert_eq!(pinned_history.observations.len(), 2);

    let current_history = fixture
        .query_observations(&ObservationQuery::latest(10))
        .expect("C07 latest compact page");
    assert_eq!(current_history.observations.len(), 3);

    let pinned_roster = fixture
        .query_sessions(&SessionQuery {
            snapshot_id: Some(initial_snapshot),
            ..SessionQuery::latest(10)
        })
        .expect("C08 historical compact roster");
    assert_eq!(pinned_roster.snapshot_id, initial_snapshot);
    assert_eq!(pinned_roster.sessions[0].observed_at_unix_ns, first_time);

    let pinned_usage = fixture
        .query_usage_history(&usage_query(Some(initial_snapshot), end), None)
        .expect("C09 historical compact usage projection");
    assert_eq!(pinned_usage.snapshot_id, initial_snapshot);
    assert_eq!(pinned_usage.days[6].native.reports, 1);
    assert_eq!(
        pinned_usage.days[6].native.input_tokens.as_deref(),
        Some("3")
    );

    let current_usage = fixture
        .query_usage_history(&usage_query(None, end), None)
        .expect("C09 latest compact usage projection");
    assert_eq!(current_usage.days[6].native.reports, 2);
    assert_eq!(
        current_usage.days[6].native.input_tokens.as_deref(),
        Some("10")
    );

    assert_eq!(SYNTHETIC_CANDIDATE_SCHEMA_VERSION, 1);
}

#[test]
fn c10_failed_admission_rolls_back_through_the_composed_entrypoint() {
    let mut fixture = SyntheticCandidateFixture::create().expect("create synthetic candidate");
    let request = batch(
        "c10-rollback-request",
        None,
        "c10-rollback-cursor",
        vec![observation(
            "c10-rollback-event",
            7 * DAY_NS,
            ObservationKind::Activity {
                category: "must roll back".to_owned(),
            },
        )],
    );

    let fault = v2_admission::test_faults::with_faults(
        v2_admission::test_faults::FaultAction::Fail,
        v2_admission::test_faults::FaultAction::None,
    );
    let result = fixture.admit_batch(&request);
    drop(fault);
    assert!(matches!(result, Err(CandidateError::Admission(_))));

    let receipt_count: i64 = fixture
        .connection
        .query_row("SELECT COUNT(*) FROM agenturm_ingest_receipts", [], |row| {
            row.get(0)
        })
        .expect("receipt count after rollback");
    let observation_count: i64 = fixture
        .connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .expect("observation count after rollback");
    let source_state_count: i64 = fixture
        .connection
        .query_row("SELECT COUNT(*) FROM agenturm_source_state", [], |row| {
            row.get(0)
        })
        .expect("source cursor count after rollback");
    assert_eq!(
        (receipt_count, observation_count, source_state_count),
        (0, 0, 0)
    );
    assert!(
        fixture
            .query_observations(&ObservationQuery::latest(10))
            .expect("C07 read remains available after rollback")
            .observations
            .is_empty()
    );
}

#[test]
fn c10_initialization_failure_never_publishes_a_partial_candidate() {
    for (stage, name) in [
        (InitializationStage::C05Schema, "C05 schema"),
        (InitializationStage::C06Indexes, "C06 indexes"),
        (
            InitializationStage::C09AuxiliarySchema,
            "C09 auxiliary schema",
        ),
        (InitializationStage::CandidateIdentity, "candidate identity"),
    ] {
        let error = SyntheticCandidateFixture::create_failing_after(stage)
            .err()
            .expect("injected failure must not return a fixture");
        assert_eq!(error, CandidateError::InjectedInitializationFailure(name));
    }
}

#[test]
fn c10_shape_validation_rejects_candidate_version_index_and_auxiliary_drift() {
    let wrong_version = SyntheticCandidateFixture::create().expect("candidate");
    wrong_version
        .connection
        .execute(
            "UPDATE agenturm_store_meta SET value = '2' WHERE key = 'storage_candidate_schema_version'",
            [],
        )
        .expect("tamper only synthetic candidate version");
    assert!(matches!(
        wrong_version.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let wrong_index = SyntheticCandidateFixture::create().expect("candidate");
    wrong_index
        .connection
        .execute_batch("DROP INDEX agenturm_usage_history_by_source_time")
        .expect("remove one synthetic C06 index");
    assert!(matches!(
        wrong_index.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let wrong_auxiliary = SyntheticCandidateFixture::create().expect("candidate");
    wrong_auxiliary
        .connection
        .execute_batch("DROP TABLE agenturm_content_grants")
        .expect("remove one synthetic C09 auxiliary table");
    assert!(matches!(
        wrong_auxiliary.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));
}

#[test]
fn c10_candidate_keeps_production_sqlite_versions_unclaimed() {
    let fixture = SyntheticCandidateFixture::create().expect("candidate");
    let user_version = fixture
        .connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .expect("candidate SQLite user_version");
    let application_id = fixture
        .connection
        .pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
        .expect("candidate SQLite application_id");
    assert_eq!(user_version, 0);
    assert_eq!(application_id, 0);

    let marker: String = fixture
        .connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            params!["storage_candidate_format"],
            |row| row.get(0),
        )
        .expect("candidate-specific format marker");
    assert_eq!(marker, "agenturm.storage-v2.synthetic-compact");
}
