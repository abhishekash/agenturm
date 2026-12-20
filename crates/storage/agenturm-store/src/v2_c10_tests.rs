//! Synthetic end-to-end entrypoint and initialization controls for C10.

use super::{
    COMPACT_SCHEMA36_CONTRACT, COMPACT_SCHEMA36_V1_CONTRACT, CandidateError, InitializationStage,
    SyntheticCandidateFixture,
};
use crate::v2_admission;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CompactCapability, ObservationBatch, ObservationIdentity, ObservationKind, SessionQuery,
    StoredObservation, StoredScope,
};
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{ObservationQuery, ReadSnapshot};
use rusqlite::{Connection, params};

const DAY_NS: u64 = 86_400_000_000_000;
const SOURCE: &str = "fixture.c10-source";
const SESSION: &str = "session-c10";

#[test]
fn c10_supported_candidate_surface_is_explicit_and_narrow() {
    let candidate = SyntheticCandidateFixture::create().expect("create synthetic candidate");
    assert_eq!(
        candidate.available_capabilities(),
        &[
            CompactCapability::BatchAdmission,
            CompactCapability::ObservationHistory,
            CompactCapability::TurnHistory,
            CompactCapability::WorkerHistory,
            CompactCapability::SessionRoster,
            CompactCapability::UsageProjection,
            CompactCapability::TelemetryAdmission,
            CompactCapability::PushExport,
        ]
    );
}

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

    assert_eq!(COMPACT_SCHEMA36_CONTRACT.target_schema_version, 36);
    assert_eq!(COMPACT_SCHEMA36_V1_CONTRACT.format_contract_version, 1);
    assert_eq!(COMPACT_SCHEMA36_CONTRACT.format_contract_version, 2);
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
    assert!(matches!(result, Err(crate::StoreError::InjectedFailure)));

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
            "UPDATE agenturm_store_meta SET value = '3' WHERE key = 'storage_format_version'",
            [],
        )
        .expect("tamper only synthetic candidate version");
    assert!(matches!(
        wrong_version.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let wrong_target_version = SyntheticCandidateFixture::create().expect("candidate");
    wrong_target_version
        .connection
        .execute(
            "UPDATE agenturm_store_meta SET value = '35'
             WHERE key = 'storage_schema_version'",
            [],
        )
        .expect("tamper compact target schema version");
    assert!(matches!(
        wrong_target_version.validate_shape(),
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

    let v1_with_telemetry_table = SyntheticCandidateFixture::create().expect("format-v2 candidate");
    v1_with_telemetry_table
        .connection
        .execute(
            "UPDATE agenturm_store_meta SET value = '1'
             WHERE key = 'storage_format_version'",
            [],
        )
        .expect("mark v2 shape as v1 without changing its objects");
    assert!(matches!(
        v1_with_telemetry_table.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let v2_without_telemetry_table =
        SyntheticCandidateFixture::create().expect("format-v2 candidate");
    v2_without_telemetry_table
        .connection
        .execute_batch("DROP TABLE agenturm_telemetry_payloads")
        .expect("remove the v2 telemetry object");
    assert!(matches!(
        v2_without_telemetry_table.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));
}

#[test]
fn c10_schema36_shape_is_exact_for_indexes_auxiliary_tables_and_history_identity() {
    let fixture = SyntheticCandidateFixture::create().expect("candidate");
    let expected = super::expected_schema_object_inventory().expect("reference schema");
    let actual = super::schema_object_inventory(&fixture.connection).expect("candidate schema");
    assert_eq!(actual, expected);

    let expected_indexes = expected
        .keys()
        .filter(|(kind, _)| kind == "index")
        .map(|(_, name)| name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for required in crate::v2_indexes::INDEX_NAMES {
        assert!(expected_indexes.contains(required));
    }

    let expected_tables = expected
        .keys()
        .filter(|(kind, _)| kind == "table")
        .map(|(_, name)| name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for required in super::AUXILIARY_TABLES {
        assert!(expected_tables.contains(required));
    }

    let identity = fixture.history_identity().expect("history identity");
    assert_eq!(identity.len(), 32);
    assert!(
        identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    fixture.validate_shape().expect("exact compact shape");
}

#[test]
fn c10_shape_validation_rejects_unexpected_objects_and_invalid_history_identity() {
    let unexpected_table = SyntheticCandidateFixture::create().expect("candidate");
    unexpected_table
        .connection
        .execute_batch("CREATE TABLE c10_unexpected_wide_object (source_id TEXT)")
        .expect("add unrelated/wide object");
    assert!(matches!(
        unexpected_table.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let unexpected_index = SyntheticCandidateFixture::create().expect("candidate");
    unexpected_index
        .connection
        .execute_batch(
            "CREATE INDEX c10_unexpected_wide_index
             ON agenturm_observations (event_id)",
        )
        .expect("add unrelated index");
    assert!(matches!(
        unexpected_index.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));

    let invalid_history_identity = SyntheticCandidateFixture::create().expect("candidate");
    invalid_history_identity
        .connection
        .execute(
            "UPDATE agenturm_store_meta SET value = 'not-an-identity'
             WHERE key = 'history_identity'",
            [],
        )
        .expect("tamper history identity");
    assert!(matches!(
        invalid_history_identity.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));
}

#[test]
fn c10_schema36_contract_rejects_schema35_and_c01_wide_schema36_without_relabeling() {
    for (user_version, marker) in [
        (35, crate::v2_migration::V2_FORMAT_MARKER),
        (36, crate::v2_migration::V2_FORMAT_MARKER),
    ] {
        let connection = Connection::open_in_memory().expect("open stale/wide fixture");
        connection
            .execute_batch(
                "CREATE TABLE agenturm_store_meta (
                    key TEXT PRIMARY KEY NOT NULL,
                    value TEXT NOT NULL
                )",
            )
            .expect("create stale baseline metadata");
        connection
            .execute(
                "INSERT INTO agenturm_store_meta(key, value)
                 VALUES ('storage_format', ?1)",
                [marker],
            )
            .expect("write baseline marker");
        connection
            .pragma_update(None, "user_version", user_version)
            .expect("set stale production schema version");

        assert!(matches!(
            super::validate_candidate_shape(&connection),
            Err(CandidateError::SchemaMismatch(_))
        ));
        let retained_version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read unchanged production schema version");
        let retained_marker: String = connection
            .query_row(
                "SELECT value FROM agenturm_store_meta
                 WHERE key = 'storage_format'",
                [],
                |row| row.get(0),
            )
            .expect("read unchanged baseline marker");
        assert_eq!(retained_version, user_version);
        assert_eq!(retained_marker, marker);
    }

    let unrecognized = SyntheticCandidateFixture::create().expect("candidate");
    unrecognized
        .connection
        .execute(
            "UPDATE agenturm_store_meta SET value = 'agenturm.unknown'
             WHERE key = 'storage_format'",
            [],
        )
        .expect("replace candidate marker");
    assert!(matches!(
        unrecognized.validate_shape(),
        Err(CandidateError::SchemaMismatch(_))
    ));
}

#[test]
fn c10_schema36_retention_and_observation_write_constraints_fail_closed() {
    let mut fixture = SyntheticCandidateFixture::create().expect("candidate");
    let initial_retention: (i64, i64, i64) = fixture
        .connection
        .query_row(
            "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("initial retention state");
    assert_eq!(initial_retention, (0, 0, 0));
    assert!(
        fixture
            .connection
            .execute(
                "UPDATE agenturm_retention_state SET cutoff_unix_ns = -1
                 WHERE singleton = 1",
                [],
            )
            .is_err(),
        "negative retention cutoff must violate the schema CHECK",
    );
    assert!(
        fixture
            .connection
            .execute(
                "UPDATE agenturm_retention_state SET snapshot_offset = 1
                 WHERE singleton = 1",
                [],
            )
            .is_err(),
        "minimum snapshot id must not fall behind the retention offset",
    );

    let request = batch(
        "c10-constraints-request",
        None,
        "c10-constraints-cursor",
        vec![observation(
            "c10-constraints-event",
            7 * DAY_NS,
            ObservationKind::Activity {
                category: "constraint fixture".to_owned(),
            },
        )],
    );
    fixture
        .admit_batch(&request)
        .expect("admit valid compact observation");
    assert!(
        fixture
            .connection
            .execute(
                "UPDATE agenturm_observations SET observed_at_unix_ns = -1",
                [],
            )
            .is_err(),
        "negative observation time must violate the compact schema CHECK",
    );
    fixture
        .validate_shape()
        .expect("valid writes preserve schema");
}

#[test]
fn c10_compact_store_claims_schema36_with_distinct_format_marker() {
    let fixture = SyntheticCandidateFixture::create().expect("candidate");
    let user_version = fixture
        .connection
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .expect("candidate SQLite user_version");
    let application_id = fixture
        .connection
        .pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))
        .expect("candidate SQLite application_id");
    assert_eq!(
        user_version,
        COMPACT_SCHEMA36_CONTRACT.target_schema_version
    );
    assert_eq!(application_id, 0);

    let marker: String = fixture
        .connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            params!["storage_format"],
            |row| row.get(0),
        )
        .expect("candidate-specific format marker");
    assert_eq!(marker, COMPACT_SCHEMA36_CONTRACT.format_marker);
    let format_version: String = fixture
        .connection
        .query_row(
            "SELECT value FROM agenturm_store_meta
             WHERE key = 'storage_format_version'",
            [],
            |row| row.get(0),
        )
        .expect("explicit compact format contract version");
    assert_eq!(
        format_version,
        COMPACT_SCHEMA36_CONTRACT
            .format_contract_version
            .to_string()
    );
    let target_schema_version: String = fixture
        .connection
        .query_row(
            "SELECT value FROM agenturm_store_meta
             WHERE key = 'storage_schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("explicit compact schema-36 target marker");
    assert_eq!(
        target_schema_version,
        COMPACT_SCHEMA36_CONTRACT.target_schema_version.to_string()
    );
}
